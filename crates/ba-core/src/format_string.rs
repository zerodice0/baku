use unicode_width::UnicodeWidthStr;

pub enum Item {
    Float(f32),
    Int(i32),
    Text(String),
}

struct Lookup<'a> {
    items: &'a [(String, Item)],
    auto: usize,
    explicit: bool,
}

impl<'a> Lookup<'a> {
    fn get(&mut self, key: &str) -> Result<&'a Item, &'static str> {
        if key.is_empty() {
            if self.explicit { return Err("Automatic format indices cannot follow explicit indices"); }
            let index = self.auto;
            self.auto += 1;
            return self.items.get(index).map(|(_, v)| v).ok_or("Format uses more inputs than provided");
        }
        self.explicit = true;
        if key.as_bytes()[0].is_ascii_digit() {
            let index = key.parse::<usize>().map_err(|_| "Invalid format index")?;
            return self.items.get(index).map(|(_, v)| v).ok_or("Format index is out of bounds");
        }
        self.items.iter().find_map(|(name, v)| (name == key).then_some(v)).ok_or("Unknown format input name")
    }

    fn length(&mut self, pattern: &mut &str) -> Result<Option<usize>, &'static str> {
        let value = if let Some(rest) = pattern.strip_prefix('{') {
            let (key, tail) = rest.split_once('}').ok_or("Unclosed format width or precision")?;
            let Item::Int(value) = self.get(key)? else { return Err("Format width and precision must be integers"); };
            *pattern = tail;
            (*value).max(0) as usize
        } else {
            let end = pattern.as_bytes().iter().take_while(|b| b.is_ascii_digit()).count();
            if end == 0 { return Ok(None); }
            let value = pattern[..end].parse::<usize>().map_err(|_| "Format width or precision is out of bounds")?;
            *pattern = &pattern[end..];
            value
        };
        if value > 65_536 { return Err("Format width or precision is out of bounds"); }
        Ok(Some(value))
    }
}

pub fn format(format: &str, items: &[(String, Item)]) -> Result<String, &'static str> {
    let mut lookup = Lookup { items, auto: 0, explicit: false };
    let mut rest = format;
    let mut output = String::with_capacity(format.len());
    while let Some(start) = rest.find(['{', '}']) {
        output.push_str(&rest[..start]);
        rest = &rest[start..];
        if rest.starts_with("{{") || rest.starts_with("}}") {
            output.push(rest.as_bytes()[0] as char);
            rest = &rest[2..];
            continue;
        }
        if rest.starts_with('}') { return Err("Unescaped '}' in format string"); }
        let mut depth = 1;
        let end = rest.bytes().enumerate().skip(1).find_map(|(i, byte)| {
            match byte { b'{' => depth += 1, b'}' => depth -= 1, _ => () }
            (depth == 0).then_some(i)
        }).ok_or("Unclosed format specifier")?;
        let spec = &rest[1..end];
        let (key, pattern) = spec.split_once(':').unwrap_or((spec, ""));
        let item = lookup.get(key)?;
        append(&mut output, item, pattern, &mut lookup)?;
        rest = &rest[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

fn padding(output: &mut String, fill: char, count: usize) {
    output.extend(std::iter::repeat_n(fill, count));
}

fn append(out: &mut String, item: &Item, mut pattern: &str, lookup: &mut Lookup<'_>) -> Result<(), &'static str> {
    if pattern.is_empty() {
        match item {
            Item::Float(value) => {
                let value = value.to_string();
                out.push_str(&value);
                if value.bytes().all(|b| b.is_ascii_digit() || b == b'-') { out.push_str(".0"); }
            }
            Item::Int(value) => out.push_str(&value.to_string()),
            Item::Text(value) => out.push_str(value),
        }
        return Ok(());
    }
    if pattern.contains('#') { return hash(out, item, pattern); }

    let mut fill = ' ';
    let mut align = None;
    let mut chars = pattern.char_indices();
    let (_, first) = chars.next().unwrap();
    if let Some((index, second)) = chars.next() && matches!(second, '<' | '>' | '^') {
        fill = first;
        align = Some(second);
        pattern = &pattern[index + 1..];
    } else if matches!(first, '<' | '>' | '^') {
        align = Some(first);
        pattern = &pattern[1..];
    }
    let number = !matches!(item, Item::Text(_));
    let mut sign = '-';
    if number && pattern.starts_with(['+', '-', ' ']) {
        sign = pattern.as_bytes()[0] as char;
        pattern = &pattern[1..];
    }
    let zero = number && pattern.starts_with('0');
    if zero { pattern = &pattern[1..]; }
    let width = lookup.length(&mut pattern)?.unwrap_or(0);
    let precision = if let Some(rest) = pattern.strip_prefix('.') {
        if matches!(item, Item::Int(_)) { return Err("Integers do not take a precision"); }
        pattern = rest;
        Some(lookup.length(&mut pattern)?.ok_or("Missing format precision")?)
    } else { None };
    let negative = match item {
        Item::Float(value) => value.is_sign_negative(),
        Item::Int(value) if pattern != "c" => *value < 0,
        _ => false,
    };
    let text = match item {
        Item::Float(value) => float(value.abs(), pattern, precision)?,
        Item::Int(value) => {
            let magnitude = value.unsigned_abs();
            match pattern {
                "" | "d" => magnitude.to_string(),
                "x" => format!("{magnitude:x}"),
                "X" => format!("{magnitude:X}"),
                "o" => format!("{magnitude:o}"),
                "b" | "B" => format!("{magnitude:b}"),
                "c" => char::from(*value as u8).to_string(),
                _ => return Err("Invalid integer format type"),
            }
        }
        Item::Text(value) => {
            if !matches!(pattern, "" | "s" | "?") { return Err("Invalid string format type"); }
            let end = precision.and_then(|n| value.char_indices().nth(n).map(|(i, _)| i)).unwrap_or(value.len());
            if pattern == "?" { format!("{:?}", &value[..end]) } else { value[..end].to_owned() }
        }
    };
    let sign = if negative { Some('-') } else if sign != '-' { Some(sign) } else { None };
    let count = width.saturating_sub(UnicodeWidthStr::width(text.as_str()) + usize::from(sign.is_some()));
    if zero && align.is_none() {
        out.extend(sign);
        padding(out, '0', count);
        out.push_str(&text);
    } else {
        let left = match align.unwrap_or(if number { '>' } else { '<' }) { '>' => count, '^' => count / 2, _ => 0 };
        padding(out, fill, left);
        out.extend(sign);
        out.push_str(&text);
        padding(out, fill, count - left);
    }
    Ok(())
}

fn float(value: f32, spec: &str, precision: Option<usize>) -> Result<String, &'static str> {
    if spec.is_empty() && precision.is_none() { return Ok(value.to_string()); }
    let code = match spec {
        "f" => c"%.*f", "F" => c"%.*F", "e" => c"%.*e", "E" => c"%.*E", "" | "g" => c"%.*g", "G" => c"%.*G",
        "a" if precision.is_some() => c"%.*a", "A" if precision.is_some() => c"%.*A",
        "a" => c"%a", "A" => c"%A", _ => return Err("Invalid float format type"),
    };
    let precision = precision.unwrap_or(6);
    let mut buf: Vec<u8> = Vec::with_capacity(precision + 64);
    let length = unsafe {
        if matches!(code.to_bytes(), b"%a" | b"%A") {
            libc::snprintf(buf.as_mut_ptr().cast(), buf.capacity(), code.as_ptr(), f64::from(value))
        } else {
            libc::snprintf(buf.as_mut_ptr().cast(), buf.capacity(), code.as_ptr(), precision as libc::c_int, f64::from(value))
        }
    };
    if length < 0 || length as usize >= buf.capacity() { return Err("Cannot format float"); }
    // snprintf wrote these UTF-8 (in the C locale, ASCII) bytes and a following NUL.
    unsafe { buf.set_len(length as usize) };
    String::from_utf8(buf).map_err(|_| "Float formatter returned non-UTF-8 content")
}

fn hash(out: &mut String, item: &Item, pattern: &str) -> Result<(), &'static str> {
    let (left, right) = pattern.split_once('.').map_or((pattern, None), |(l, r)| (l, Some(r)));
    if !left.bytes().all(|b| b == b'#') || right.is_some_and(|r| r.is_empty() || !r.bytes().all(|b| b == b'#')) {
        return Err("Invalid hash format pattern");
    }
    let precision = right.map(str::len);
    let width = left.len();
    let (text, pad) = match (item, precision) {
        (Item::Int(value), _) => (value.to_string(), width),
        (Item::Float(value), Some(precision)) => (format!("{value:.precision$}"), width + precision + 1),
        (Item::Float(value), None) => ((value.round() as i64).to_string(), width),
        (Item::Text(_), _) => return Err("Hash formatting requires a number"),
    };
    if let Some(magnitude) = text.strip_prefix('-') {
        out.push('-');
        padding(out, '0', pad.saturating_sub(text.len()));
        out.push_str(magnitude);
    } else {
        padding(out, '0', pad.saturating_sub(text.len()));
        out.push_str(&text);
    }
    if let (Item::Int(_), Some(precision)) = (item, precision) {
        out.push('.');
        padding(out, '0', precision);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_dynamic_precision_and_hash_template_preserve_sign_and_padding() {
        let items = [
            ("value".into(), Item::Float(-3.125)),
            ("width".into(), Item::Int(9)),
            ("digits".into(), Item::Int(3)),
            ("index".into(), Item::Int(-7)),
        ];
        assert_eq!(
            format("{{{value:0{width}.{digits}f}}} / {index:####.##}", &items).unwrap(),
            "{-0003.125} / -007.00",
        );
    }

    #[test]
    fn automatic_arguments_can_precede_but_not_follow_named_arguments() {
        let items = [("name".into(), Item::Text("éclair".into())), ("length".into(), Item::Float(2.))];
        assert_eq!(format("{:.2} {length}", &items).unwrap(), "éc 2.0");
        assert!(format("{name} {}", &items).is_err());
    }
}
