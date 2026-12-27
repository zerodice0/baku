//! Python's `str`, `repr`, `format`, `%` and `str.format` over driver values.

use super::{EvalError, MAX_VALUE_LEN, NumKind, Val, exact_integer};
use std::fmt::Write;
use std::sync::Arc;

/// Python's shortest float representation.
fn float_repr(v: f64, out: &mut String) {
    if !v.is_finite() {
        out.push_str(if v.is_nan() { "nan" } else if v > 0.0 { "inf" } else { "-inf" });
        return;
    }
    let scientific = format!("{v:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..16).contains(&exponent) {
        let start = out.len();
        let _ = write!(out, "{v}");
        if !out[start..].contains('.') {
            out.push_str(".0");
        }
    } else {
        let sign = if exponent < 0 { '-' } else { '+' };
        let _ = write!(out, "{mantissa}e{sign}{:02}", exponent.abs());
    }
}

pub(super) fn repr(value: &Val, out: &mut String) -> Result<(), EvalError> {
    if out.len() > MAX_VALUE_LEN {
        return Err(EvalError::Limit);
    }
    let join = |items: &[Val], out: &mut String| -> Result<(), EvalError> {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            repr(item, out)?;
        }
        Ok(())
    };
    match value {
        Val::Num(v, kind) => match kind {
            NumKind::Bool => out.push_str(if *v != 0.0 { "True" } else { "False" }),
            NumKind::Int if v.is_finite() => {
                let _ = write!(out, "{v:.0}");
            }
            _ => float_repr(*v, out),
        },
        Val::Text(text) => {
            let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
            out.push(quote);
            for c in text.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if c == quote => {
                        out.push('\\');
                        out.push(c);
                    }
                    c if c.is_control() && u32::from(c) < 256 => {
                        let _ = write!(out, "\\x{:02x}", u32::from(c));
                    }
                    c => out.push(c),
                }
            }
            out.push(quote);
        }
        Val::None => out.push_str("None"),
        Val::Seq(items, list) => {
            out.push(if *list { '[' } else { '(' });
            join(items, out)?;
            if !list && items.len() == 1 {
                out.push(',');
            }
            out.push(if *list { ']' } else { ')' });
        }
        Val::Set(items) if items.is_empty() => out.push_str("set()"),
        Val::Set(items) => {
            out.push('{');
            join(items, out)?;
            out.push('}');
        }
        Val::Dict(pairs) => {
            out.push('{');
            for (i, (key, value)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                repr(key, out)?;
                out.push_str(": ");
                repr(value, out)?;
            }
            out.push('}');
        }
        Val::Type(tag) => {
            let _ = write!(out, "<class '{}'>", tag.name());
        }
        Val::Builtin(name) => {
            let _ = write!(out, "<built-in function {name}>");
        }
        // Object addresses differ on every run of Blender.
        Val::Func(_) => out.push_str("<function <lambda> at 0x7f0000000000>"),
        Val::Iter(_) | Val::Method(..) => return Err(EvalError::Type),
    }
    Ok(())
}

pub(super) fn str_of(value: &Val) -> Result<Arc<str>, EvalError> {
    if let Val::Text(text) = value {
        return Ok(text.clone());
    }
    let mut out = String::new();
    repr(value, &mut out)?;
    Ok(out.into())
}

/// `ascii()`: `repr` with non-ASCII characters escaped.
pub(super) fn ascii_of(value: &Val) -> Result<String, EvalError> {
    let mut out = String::new();
    repr(value, &mut out)?;
    let mut ascii = String::with_capacity(out.len());
    for c in out.chars() {
        let code = u32::from(c);
        if c.is_ascii() {
            ascii.push(c);
        } else if code < 256 {
            let _ = write!(ascii, "\\x{code:02x}");
        } else if code < 0x10000 {
            let _ = write!(ascii, "\\u{code:04x}");
        } else {
            let _ = write!(ascii, "\\U{code:08x}");
        }
    }
    Ok(ascii)
}

fn convert(value: &Val, conversion: char) -> Result<Val, EvalError> {
    Ok(match conversion {
        's' => Val::Text(str_of(value)?),
        'r' => {
            let mut out = String::new();
            repr(value, &mut out)?;
            Val::Text(out.into())
        }
        'a' => Val::Text(ascii_of(value)?.into()),
        _ => return Err(EvalError::Type),
    })
}

#[derive(Default, Clone, Copy)]
struct Spec {
    fill: Option<char>,
    align: Option<char>,
    sign: Option<char>,
    coerce_zero: bool,
    alternate: bool,
    zero: bool,
    width: usize,
    grouping: Option<char>,
    precision: Option<usize>,
    kind: Option<char>,
}

fn parse_spec(spec: &str) -> Result<Spec, EvalError> {
    let chars: Vec<char> = spec.chars().collect();
    let mut out = Spec::default();
    let mut i = 0;
    let is_align = |c: Option<&char>| c.is_some_and(|c| "<>=^".contains(*c));
    if is_align(chars.get(1)) {
        out.fill = Some(chars[0]);
        out.align = Some(chars[1]);
        i = 2;
    } else if is_align(chars.first()) {
        out.align = Some(chars[0]);
        i = 1;
    }
    let next = |i: &mut usize, allowed: &str| {
        chars.get(*i).copied().filter(|c| allowed.contains(*c)).inspect(|_| *i += 1)
    };
    out.sign = next(&mut i, "+- ");
    out.coerce_zero = next(&mut i, "z").is_some();
    out.alternate = next(&mut i, "#").is_some();
    out.zero = next(&mut i, "0").is_some();
    let number = |i: &mut usize| -> Result<Option<usize>, EvalError> {
        let mut value = None;
        while let Some(digit) = chars.get(*i).and_then(|c| c.to_digit(10)) {
            let next = value.unwrap_or(0) * 10 + digit as usize;
            if next > MAX_VALUE_LEN {
                return Err(EvalError::Limit);
            }
            value = Some(next);
            *i += 1;
        }
        Ok(value)
    };
    out.width = number(&mut i)?.unwrap_or(0);
    out.grouping = next(&mut i, ",_");
    if next(&mut i, ".").is_some() {
        out.precision = Some(number(&mut i)?.ok_or(EvalError::Type)?);
    }
    out.kind = chars.get(i).copied();
    if chars.len() > i + 1 {
        return Err(EvalError::Type);
    }
    Ok(out)
}

fn group(digits: &str, separator: char, size: usize) -> String {
    let len = digits.len();
    let mut out = String::with_capacity(len + len / size);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(size) {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// Assemble `sign prefix integer rest` to the width of the spec. `integer`
/// is the digit run that grouping and zero padding apply to.
fn pad_number(spec: Spec, sign: &str, prefix: &str, integer: &str, rest: &str, group_size: usize) -> String {
    let align = spec.align.unwrap_or(if spec.zero { '=' } else { '>' });
    let fill = spec.fill.unwrap_or(if spec.zero && spec.align.is_none() { '0' } else { ' ' });
    let fixed = sign.len() + prefix.len() + rest.chars().count();
    let digits = !integer.is_empty() && integer.bytes().all(|b| b.is_ascii_hexdigit());
    let mut integer = integer.to_owned();
    let integer = match spec.grouping {
        Some(separator) if digits => {
            let mut grouped = group(&integer, separator, group_size);
            if fill == '0' && align == '=' {
                while grouped.len() + fixed < spec.width {
                    integer.insert(0, '0');
                    grouped = group(&integer, separator, group_size);
                }
            }
            grouped
        }
        _ => integer,
    };
    let length = fixed + integer.chars().count();
    let padding = spec.width.saturating_sub(length);
    let pad = |n: usize| std::iter::repeat_n(fill, n).collect::<String>();
    match align {
        '<' => format!("{sign}{prefix}{integer}{rest}{}", pad(padding)),
        '^' => format!("{}{sign}{prefix}{integer}{rest}{}", pad(padding / 2), pad(padding - padding / 2)),
        '=' => format!("{sign}{prefix}{}{integer}{rest}", pad(padding)),
        _ => format!("{}{sign}{prefix}{integer}{rest}", pad(padding)),
    }
}

fn scientific(x: f64, precision: usize) -> (String, i32) {
    let text = format!("{x:.precision$e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    (mantissa.to_owned(), exponent.parse().unwrap_or(0))
}

fn exponent_text(exponent: i32, upper: bool) -> String {
    let e = if upper { 'E' } else { 'e' };
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{e}{sign}{:02}", exponent.abs())
}

/// The digits of a finite non-negative float for conversion `kind`, `None`
/// standing for no conversion type.
fn float_digits(x: f64, kind: Option<char>, precision: Option<usize>, alternate: bool) -> Result<String, EvalError> {
    let upper = matches!(kind, Some('E' | 'F' | 'G'));
    Ok(match kind {
        Some('f' | 'F') => {
            let p = precision.unwrap_or(6);
            let mut out = format!("{x:.p$}");
            if alternate && p == 0 {
                out.push('.');
            }
            out
        }
        Some('e' | 'E') => {
            let p = precision.unwrap_or(6);
            let (mut mantissa, exponent) = scientific(x, p);
            if alternate && p == 0 {
                mantissa.push('.');
            }
            mantissa + &exponent_text(exponent, upper)
        }
        None if precision.is_none() => {
            let mut out = String::new();
            float_repr(x, &mut out);
            out
        }
        Some('g' | 'G' | 'n') | None => {
            let p = precision.unwrap_or(6).max(1);
            let (mantissa, exponent) = scientific(x, p - 1);
            let limit = if kind.is_none() { p as i32 - 1 } else { p as i32 };
            let strip = |text: String| {
                if alternate || !text.contains('.') {
                    text
                } else {
                    text.trim_end_matches('0').trim_end_matches('.').to_owned()
                }
            };
            if exponent < -4 || exponent >= limit {
                let mut mantissa = strip(mantissa);
                if alternate && !mantissa.contains('.') {
                    mantissa.push('.');
                }
                mantissa + &exponent_text(exponent, upper)
            } else {
                let decimals = (p as i32 - 1 - exponent).max(0) as usize;
                let mut out = strip(format!("{x:.decimals$}"));
                if alternate && !out.contains('.') {
                    out.push('.');
                }
                if kind.is_none() && !out.contains('.') {
                    out.push_str(".0");
                }
                out
            }
        }
        _ => return Err(EvalError::Type),
    })
}

fn format_float(value: f64, spec: Spec) -> Result<String, EvalError> {
    let kind = spec.kind;
    if !matches!(kind, None | Some('e' | 'E' | 'f' | 'F' | 'g' | 'G' | 'n' | '%')) {
        return Err(EvalError::Type);
    }
    if kind == Some('n') && spec.grouping.is_some() {
        return Err(EvalError::Type);
    }
    if spec.precision.is_some_and(|p| p > 1100) {
        return Err(EvalError::Limit);
    }
    let percent = kind == Some('%');
    let x = if percent { value * 100.0 } else { value };
    let upper = matches!(kind, Some('E' | 'F' | 'G'));
    let mut body = if x.is_finite() {
        float_digits(x.abs(), if percent { Some('f') } else { kind }, spec.precision, spec.alternate)?
    } else {
        let name = if x.is_nan() { "nan" } else { "inf" };
        if upper { name.to_uppercase() } else { name.to_owned() }
    };
    if percent {
        body.push('%');
    }
    let zero = body.bytes().all(|b| !b.is_ascii_digit() || b == b'0');
    let negative = x.is_sign_negative() && !x.is_nan() && !(spec.coerce_zero && x.is_finite() && zero);
    let sign = match (negative, spec.sign) {
        (true, _) => "-",
        (false, Some('+')) => "+",
        (false, Some(' ')) => " ",
        _ => "",
    };
    let split = body.find(|c: char| !c.is_ascii_digit()).unwrap_or(body.len());
    let (integer, rest) = body.split_at(split);
    Ok(pad_number(spec, sign, "", integer, rest, 3))
}

fn format_integer(value: f64, spec: Spec) -> Result<String, EvalError> {
    if spec.precision.is_some() || spec.coerce_zero {
        return Err(EvalError::Type);
    }
    let kind = spec.kind.unwrap_or('d');
    if kind == 'c' {
        if spec.sign.is_some() || spec.alternate || spec.grouping.is_some() {
            return Err(EvalError::Type);
        }
        let code = u32::try_from(exact_integer(value)?).map_err(|_| EvalError::Math)?;
        let c = char::from_u32(code).ok_or(EvalError::Math)?;
        return Ok(pad_number(spec, "", "", "", &c.to_string(), 3));
    }
    let valid_grouping = match spec.grouping {
        None => true,
        Some(',') => kind == 'd',
        _ => kind != 'n',
    };
    if !valid_grouping {
        return Err(EvalError::Type);
    }
    if !value.is_finite() {
        return Err(EvalError::Math);
    }
    let magnitude = value.abs();
    if magnitude >= 2.0f64.powi(127) {
        return Err(EvalError::Limit);
    }
    let magnitude = magnitude as u128;
    let (digits, prefix, size) = match kind {
        'd' | 'n' => (format!("{magnitude}"), "", 3),
        'b' => (format!("{magnitude:b}"), "0b", 4),
        'o' => (format!("{magnitude:o}"), "0o", 4),
        'x' => (format!("{magnitude:x}"), "0x", 4),
        'X' => (format!("{magnitude:X}"), "0X", 4),
        _ => return Err(EvalError::Type),
    };
    let sign = match (value < 0.0, spec.sign) {
        (true, _) => "-",
        (false, Some('+')) => "+",
        (false, Some(' ')) => " ",
        _ => "",
    };
    let prefix = if spec.alternate { prefix } else { "" };
    Ok(pad_number(spec, sign, prefix, &digits, "", size))
}

fn format_text(text: &str, spec: Spec) -> Result<String, EvalError> {
    if !matches!(spec.kind, None | Some('s'))
        || spec.sign.is_some()
        || spec.coerce_zero
        || spec.alternate
        || spec.align == Some('=')
        || spec.grouping.is_some()
    {
        return Err(EvalError::Type);
    }
    let text: String = match spec.precision {
        Some(precision) => text.chars().take(precision).collect(),
        None => text.to_owned(),
    };
    let fill = spec.fill.unwrap_or(if spec.zero { '0' } else { ' ' });
    let padding = spec.width.saturating_sub(text.chars().count());
    let pad = |n: usize| std::iter::repeat_n(fill, n).collect::<String>();
    Ok(match spec.align.unwrap_or('<') {
        '>' => pad(padding) + &text,
        '^' => pad(padding / 2) + &text + &pad(padding - padding / 2),
        _ => text + &pad(padding),
    })
}

/// `format(value, spec)`.
pub(super) fn format(value: &Val, spec: &str) -> Result<String, EvalError> {
    if spec.is_empty() {
        return Ok(str_of(value)?.to_string());
    }
    let parsed = parse_spec(spec)?;
    match value {
        Val::Num(v, NumKind::Float) => format_float(*v, parsed),
        Val::Num(v, _) => match parsed.kind {
            Some('e' | 'E' | 'f' | 'F' | 'g' | 'G' | '%') => format_float(*v, parsed),
            _ => format_integer(*v, parsed),
        },
        Val::Text(text) => format_text(text, parsed),
        _ => Err(EvalError::Type),
    }
}

/// `template % args`.
pub(super) fn printf(template: &str, args: &Val) -> Result<String, EvalError> {
    let tuple = match args {
        Val::Seq(items, false) => Some(items.as_slice()),
        _ => None,
    };
    // Objects with `__getitem__` other than strings count as mappings.
    let mapping = matches!(args, Val::Dict(_) | Val::Seq(_, true));
    let mut used = 0;
    let mut next = || -> Result<Val, EvalError> {
        let value = match tuple {
            Some(items) => items.get(used).cloned(),
            None => (used == 0).then(|| args.clone()),
        };
        used += 1;
        value.ok_or(EvalError::Type)
    };
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if out.len() > MAX_VALUE_LEN {
            return Err(EvalError::Limit);
        }
        if c != '%' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            out.push('%');
            continue;
        }
        let mut keyed = None;
        if chars.peek() == Some(&'(') {
            chars.next();
            let Val::Dict(pairs) = args else { return Err(EvalError::Type) };
            let mut key = String::new();
            let mut depth = 1;
            loop {
                let c = chars.next().ok_or(EvalError::Type)?;
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
                key.push(c);
            }
            let key = Val::Text(key.into());
            keyed = Some(pairs.iter().find(|(k, _)| k.equal(&key)).ok_or(EvalError::Index)?.1.clone());
        }
        let mut spec = Spec::default();
        while let Some(&flag) = chars.peek().filter(|c| "-+ #0".contains(**c)) {
            chars.next();
            match flag {
                '-' => spec.align = Some('<'),
                '+' => spec.sign = Some('+'),
                ' ' => spec.sign = spec.sign.or(Some(' ')),
                '#' => spec.alternate = true,
                _ => spec.zero = true,
            }
        }
        let mut count = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| -> Result<Option<i64>, EvalError> {
            if chars.peek() == Some(&'*') {
                chars.next();
                return match next()? {
                    Val::Num(v, NumKind::Int | NumKind::Bool) => Ok(Some(exact_integer(v)?)),
                    _ => Err(EvalError::Type),
                };
            }
            let mut value = None;
            while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
                chars.next();
                value = Some(value.unwrap_or(0) * 10 + i64::from(digit));
                if value > Some(MAX_VALUE_LEN as i64) {
                    return Err(EvalError::Limit);
                }
            }
            Ok(value)
        };
        if let Some(width) = count(&mut chars)? {
            if width < 0 {
                spec.align = Some('<');
            }
            let width = width.unsigned_abs() as usize;
            if width > MAX_VALUE_LEN {
                return Err(EvalError::Limit);
            }
            spec.width = width;
        }
        if chars.peek() == Some(&'.') {
            chars.next();
            spec.precision = Some(count(&mut chars)?.unwrap_or(0).max(0) as usize);
        }
        while chars.peek().is_some_and(|c| "hlL".contains(*c)) {
            chars.next();
        }
        let conversion = chars.next().ok_or(EvalError::Type)?;
        let value = match keyed {
            Some(value) => value,
            None => next()?,
        };
        if spec.align == Some('<') {
            spec.zero = false;
        }
        match conversion {
            's' | 'r' | 'a' => {
                let Val::Text(text) = convert(&value, conversion)? else { return Err(EvalError::Type) };
                let text_spec = Spec {
                    align: Some(spec.align.unwrap_or('>')),
                    width: spec.width,
                    precision: spec.precision,
                    ..Spec::default()
                };
                out.push_str(&format_text(&text, text_spec)?);
            }
            'c' => {
                let c = match &value {
                    Val::Num(v, NumKind::Int | NumKind::Bool) => {
                        let code = u32::try_from(exact_integer(*v)?).map_err(|_| EvalError::Math)?;
                        char::from_u32(code).ok_or(EvalError::Math)?
                    }
                    Val::Text(text) if text.chars().count() == 1 => text.chars().next().unwrap_or_default(),
                    _ => return Err(EvalError::Type),
                };
                let text_spec = Spec {
                    align: Some(spec.align.unwrap_or('>')),
                    width: spec.width,
                    ..Spec::default()
                };
                out.push_str(&format_text(&c.to_string(), text_spec)?);
            }
            'd' | 'i' | 'u' | 'o' | 'x' | 'X' => {
                let Val::Num(v, kind) = value else { return Err(EvalError::Type) };
                let decimal = matches!(conversion, 'd' | 'i' | 'u');
                if !decimal && kind == NumKind::Float {
                    return Err(EvalError::Type);
                }
                if !v.is_finite() {
                    return Err(EvalError::Math);
                }
                // Precision is the minimum number of digits.
                let minimum = spec.precision.take().unwrap_or(0);
                spec.kind = Some(if decimal { 'd' } else { conversion });
                let plain = Spec { width: 0, align: None, zero: false, alternate: false, sign: None, ..spec };
                let mut digits = format_integer(v.trunc().abs(), plain)?;
                while digits.len() < minimum {
                    digits.insert(0, '0');
                }
                let sign = match (v.trunc() < 0.0, spec.sign) {
                    (true, _) => "-",
                    (false, Some('+')) => "+",
                    (false, Some(' ')) => " ",
                    _ => "",
                };
                let prefix = match conversion {
                    'o' if spec.alternate => "0o",
                    'x' if spec.alternate => "0x",
                    'X' if spec.alternate => "0X",
                    _ => "",
                };
                out.push_str(&pad_number(spec, sign, prefix, &digits, "", 3));
            }
            'e' | 'E' | 'f' | 'F' | 'g' | 'G' => {
                let Val::Num(v, _) = value else { return Err(EvalError::Type) };
                spec.kind = Some(conversion);
                spec.precision = Some(spec.precision.unwrap_or(6));
                out.push_str(&format_float(v, spec)?);
            }
            _ => return Err(EvalError::Type),
        }
    }
    let unused = match tuple {
        Some(items) => used < items.len(),
        None => used == 0 && !mapping,
    };
    if unused {
        return Err(EvalError::Type);
    }
    Ok(out)
}

/// Read attribute `name` of a number.
pub(super) fn number_attribute(value: &Val, name: &str) -> Result<Val, EvalError> {
    let Val::Num(v, kind) = value else { return Err(EvalError::Type) };
    let integral = if *kind == NumKind::Float { NumKind::Float } else { NumKind::Int };
    Ok(match (name, kind) {
        ("real", _) => Val::Num(*v, integral),
        ("imag", _) => Val::Num(0.0, integral),
        ("numerator", NumKind::Int | NumKind::Bool) => Val::Num(*v, NumKind::Int),
        ("denominator", NumKind::Int | NumKind::Bool) => Val::Num(1.0, NumKind::Int),
        _ => return Err(EvalError::Type),
    })
}

struct Fields<'a> {
    args: &'a [Val],
    keywords: &'a [(Arc<str>, Val)],
    automatic: usize,
    manual: bool,
}

impl Fields<'_> {
    fn render(&mut self, template: &str, nesting: usize, out: &mut String) -> Result<(), EvalError> {
        let chars: Vec<char> = template.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if out.len() > MAX_VALUE_LEN {
                return Err(EvalError::Limit);
            }
            let c = chars[i];
            i += 1;
            if c == '}' {
                if chars.get(i) != Some(&'}') {
                    return Err(EvalError::Type);
                }
                out.push('}');
                i += 1;
                continue;
            }
            if c != '{' {
                out.push(c);
                continue;
            }
            if chars.get(i) == Some(&'{') {
                out.push('{');
                i += 1;
                continue;
            }
            let start = i;
            let mut depth = 1;
            while depth > 0 {
                match chars.get(i) {
                    Some('{') => depth += 1,
                    Some('}') => depth -= 1,
                    Some(_) => {}
                    None => return Err(EvalError::Type),
                }
                i += 1;
            }
            self.field(&chars[start..i - 1], nesting, out)?;
        }
        Ok(())
    }

    /// One `{name[!conversion][:spec]}` replacement field.
    fn field(&mut self, field: &[char], nesting: usize, out: &mut String) -> Result<(), EvalError> {
        let mut end = 0;
        let mut bracket = false;
        while end < field.len() {
            match field[end] {
                '[' => bracket = true,
                ']' => bracket = false,
                '!' | ':' if !bracket => break,
                _ => {}
            }
            end += 1;
        }
        let name = &field[..end];
        let mut rest = &field[end..];
        let split = name.iter().position(|&c| c == '.' || c == '[').unwrap_or(name.len());
        let head: String = name[..split].iter().collect();
        let mut value = if head.is_empty() || head.bytes().all(|b| b.is_ascii_digit()) {
            let index = if head.is_empty() {
                if self.manual {
                    return Err(EvalError::Type);
                }
                self.automatic += 1;
                self.automatic - 1
            } else {
                if self.automatic > 0 {
                    return Err(EvalError::Type);
                }
                self.manual = true;
                head.parse().map_err(|_| EvalError::Index)?
            };
            self.args.get(index).cloned().ok_or(EvalError::Index)?
        } else {
            self.keywords.iter().find(|(k, _)| **k == *head).ok_or(EvalError::Index)?.1.clone()
        };
        let mut at = split;
        while at < name.len() {
            if name[at] == '.' {
                let next = name[at + 1..].iter().position(|&c| c == '.' || c == '[')
                    .map_or(name.len(), |n| at + 1 + n);
                let attribute: String = name[at + 1..next].iter().collect();
                value = number_attribute(&value, &attribute)?;
                at = next;
            } else {
                let close = name[at..].iter().position(|&c| c == ']').ok_or(EvalError::Type)? + at;
                let key: String = name[at + 1..close].iter().collect();
                let digits = !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit());
                value = match &value {
                    Val::Dict(pairs) => {
                        let key = if digits {
                            Val::Num(key.parse().map_err(|_| EvalError::Index)?, NumKind::Int)
                        } else {
                            Val::Text(key.into())
                        };
                        pairs.iter().find(|(k, _)| k.equal(&key)).ok_or(EvalError::Index)?.1.clone()
                    }
                    Val::Seq(items, _) if digits => items
                        .get(key.parse::<usize>().map_err(|_| EvalError::Index)?)
                        .cloned()
                        .ok_or(EvalError::Index)?,
                    Val::Text(text) if digits => Val::Text(
                        text.chars()
                            .nth(key.parse().map_err(|_| EvalError::Index)?)
                            .ok_or(EvalError::Index)?
                            .to_string()
                            .into(),
                    ),
                    _ => return Err(EvalError::Type),
                };
                at = close + 1;
            }
        }
        if rest.first() == Some(&'!') {
            let conversion = *rest.get(1).ok_or(EvalError::Type)?;
            value = convert(&value, conversion)?;
            rest = &rest[2..];
        }
        let spec = match rest.first() {
            None => String::new(),
            Some(':') => {
                let spec: String = rest[1..].iter().collect();
                if spec.contains('{') {
                    if nesting > 0 {
                        return Err(EvalError::Type);
                    }
                    let mut expanded = String::new();
                    self.render(&spec, nesting + 1, &mut expanded)?;
                    expanded
                } else {
                    spec
                }
            }
            Some(_) => return Err(EvalError::Type),
        };
        out.push_str(&format(&value, &spec)?);
        Ok(())
    }
}

/// `template.format(*args, **keywords)`.
pub(super) fn str_format(template: &str, args: &[Val], keywords: &[(Arc<str>, Val)]) -> Result<String, EvalError> {
    let mut fields = Fields { args, keywords, automatic: 0, manual: false };
    let mut out = String::new();
    fields.render(template, 0, &mut out)?;
    Ok(out)
}

/// `{value!conversion}` of an f-string, before its format spec.
pub(super) fn converted(value: Val, conversion: Option<char>) -> Result<Val, EvalError> {
    match conversion {
        Some(conversion) => convert(&value, conversion),
        None => Ok(value),
    }
}
