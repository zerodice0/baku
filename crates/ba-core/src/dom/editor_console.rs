use super::{Handle, Key, NativeEngine, Result, ShimError, edit::Edit};

#[derive(Debug, PartialEq, Eq)]
pub struct ConsoleLine {
    pub text: String,
    pub cursor: i32,
    pub kind: i32,
}

fn contents(line: ba_blend::Value<'_>) -> Result<&str> {
    let len = usize::try_from(line.int("len")).map_err(|_| ShimError::value("invalid console line length"))?;
    let data = line.data("line").unwrap_or(&[]).get(..len)
        .ok_or_else(|| ShimError::value("truncated console line"))?;
    std::str::from_utf8(data).map_err(|e| ShimError::value(e.to_string()))
}

impl NativeEngine {
    pub fn text_line_jump(&mut self,digit:u8)->i64 {
        let now=std::time::Instant::now();
        let previous=self.editor_clipboard.text_line_jump
            .filter(|&(then,_)|now.duration_since(then).as_secs()<1).map_or(0,|(_,line)|line);
        let next=previous.saturating_mul(10).saturating_add(i64::from(digit));
        self.editor_clipboard.text_line_jump=Some((now,next));
        next.saturating_sub(1)
    }

    pub fn console_lines(&self, space: Handle, history: bool) -> Result<Vec<ConsoleLine>> {
        let value = self.value(space)?;
        if value.ty() != "SpaceConsole" { return Err(ShimError::value("expected a Console editor")); }
        value.list(if history { "history" } else { "scrollback" }).map(|line| Ok(ConsoleLine {
            text: contents(line)?.into(), cursor: line.int("cursor") as i32, kind: line.int("type") as i32,
        })).collect()
    }

    pub fn console_update(&mut self, space: Handle, language: &str, selection: [i32; 2], history: Option<&[ConsoleLine]>, clear_output: bool, output: &[ConsoleLine]) -> Result<()> {
        let value = self.value(space)?;
        if value.ty() != "SpaceConsole" { return Err(ShimError::value("expected a Console editor")); }
        let old_selection = [value.int("sel_start") as i32, value.int("sel_end") as i32];
        let changed_language = value.string("language") != language;
        if history.is_none() && !clear_output && output.is_empty() && !changed_language && old_selection == selection {
            return Ok(());
        }
        let key = space.key;
        self.edit(|edit| {
            if let Some(lines) = history { replace_suffix(edit, key, "history", lines)?; }
            if clear_output { replace_suffix(edit, key, "scrollback", &[])?; }
            for line in output { append(edit, key, "scrollback", line)?; }
            if old_selection != selection {
                edit.int(key,"sel_start",i64::from(selection[0]))?;
                edit.int(key,"sel_end",i64::from(selection[1]))?;
            }
            if changed_language { edit.string(key,"language",language)?; }
            Ok(())
        })
    }
}

fn replace_suffix(edit: &mut Edit<'_>, owner: Key, list: &str, lines: &[ConsoleLine]) -> Result<()> {
    let value = edit.value(owner)?;
    let mut current = value.list(list).peekable();
    let mut first = 0;
    while let Some((line, new)) = current.peek().zip(lines.get(first)) {
        if contents(*line)? != new.text || line.int("cursor") != i64::from(new.cursor)
            || line.int("type") != i64::from(new.kind)
        { break; }
        current.next(); first += 1;
    }
    let replaced: Vec<_> = current.map(|v| (v.old(), v.ptr("line"))).collect();
    for (addr, data) in replaced {
        let key = Key::data(owner.owner, addr);
        edit.unlink(owner, list, key)?;
        if data != 0 { edit.delete(Key::data(owner.owner, data))?; }
        edit.delete(key)?;
    }
    for line in &lines[first..] { append(edit, owner, list, line)?; }
    Ok(())
}

fn append(edit: &mut Edit<'_>, owner: Key, list: &str, line: &ConsoleLine) -> Result<()> {
    let length = i32::try_from(line.text.len()).ok().filter(|&n| n < i32::MAX)
        .ok_or_else(|| ShimError::range("console line is too large"))?;
    if line.text.contains('\0') { return Err(ShimError::value("console line contains NUL")); }
    let mut bytes = Vec::with_capacity(length as usize + 1);
    bytes.extend_from_slice(line.text.as_bytes()); bytes.push(0);
    let block = edit.add(owner.owner, "ConsoleLine", 1)?;
    let raw = edit.raw(owner.owner, &bytes)?;
    edit.ptr(block,"line",raw.old)?;
    edit.int(block,"len",i64::from(length))?;
    edit.int(block,"len_alloc",i64::from(length)+1)?;
    edit.int(block,"cursor",i64::from(line.cursor.clamp(0,length)))?;
    edit.int(block,"type",i64::from(line.kind))?;
    edit.push(owner,list,block)
}
