//! Pure-Rust hardened ESM import specifier scanner for validating closed package import graphs.
//!
//! Recognizes:
//! - `import ... from "spec"` / `import "spec"`
//! - `export ... from "spec"`
//! - `import("spec")` (enumerated literal dynamic import leaf)
//!
//! Properly lexes JS comments (`//`, `/* */`), string literals (`'...'`, `"..."`),
//! template literals (including nested `${ ... }` expressions with full bounds checking),
//! and RegExp literals (`/pattern/flags` with `[...]` character classes and `\/` escapes)
//! so neither regex-hidden imports nor valid JS regexes cause bypasses or false rejections.
//! Ignores property accesses like `obj.import(x)` and `import.meta`.
//! Rejects non-literal dynamic `import(expr)` so every reachable module is statically known
//! and verified against `integrity.json` and the selected operation's closure.

use crate::error::{ExtError, ExtErrorCode, ExtResult};

/// Builtin Psychoscript modules that extensions may import.
pub const ALLOWED_BUILTINS: &[&str] = &["bpy", "mathutils", "bpy_extras.object_utils"];

/// Scan an ESM source file and return all imported specifiers in source order.
pub fn scan_imports(source: &str, file_path: &str) -> ExtResult<Vec<String>> {
    let tokens = tokenize(source, file_path)?;
    let mut specs = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let preceded_by_dot = i > 0 && matches!(tokens[i - 1], Tok::Punct('.'));
        match &tokens[i] {
            Tok::Ident(word) if word == "import" && !preceded_by_dot => {
                // Skip `import.meta`
                if matches!(tokens.get(i + 1), Some(Tok::Punct('.'))) {
                    i += 2;
                    continue;
                }
                // Dynamic `import(...)`
                if matches!(tokens.get(i + 1), Some(Tok::Punct('('))) {
                    match (tokens.get(i + 2), tokens.get(i + 3)) {
                        (Some(Tok::Str(spec)), Some(Tok::Punct(')'))) => {
                            specs.push(spec.clone());
                            i += 4;
                            continue;
                        }
                        (Some(Tok::Str(spec)), Some(Tok::Punct(','))) => {
                            // `import("spec", { with: ... })`
                            specs.push(spec.clone());
                            i += 3;
                            continue;
                        }
                        _ => {
                            return Err(ExtError::new(
                                ExtErrorCode::UndeclaredImport,
                                format!(
                                    "non-literal dynamic import() in '{file_path}' is refused; extension imports must be static or string-literal leaves"
                                ),
                            ));
                        }
                    }
                }
                // Side-effect import: `import "spec"`
                if let Some(Tok::Str(spec)) = tokens.get(i + 1) {
                    specs.push(spec.clone());
                    i += 2;
                    continue;
                }
                // Static `import ... from "spec"`
                let mut j = i + 1;
                while j < tokens.len() {
                    if matches!(&tokens[j], Tok::Punct(';')) {
                        break;
                    }
                    if matches!(&tokens[j], Tok::Ident(w) if w == "from")
                        && let Some(Tok::Str(spec)) = tokens.get(j + 1)
                    {
                        specs.push(spec.clone());
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                i = j;
            }
            Tok::Ident(word) if word == "export" && !preceded_by_dot => {
                // Re-export: `export { ... } from "spec"` or `export * from "spec"`
                let mut j = i + 1;
                let mut depth = 0usize;
                while j < tokens.len() {
                    match &tokens[j] {
                        Tok::Punct('{') => depth += 1,
                        Tok::Punct('}') => depth = depth.saturating_sub(1),
                        Tok::Punct(';') if depth == 0 => break,
                        Tok::Ident(w) if w == "from" && depth == 0 => {
                            if let Some(Tok::Str(spec)) = tokens.get(j + 1) {
                                specs.push(spec.clone());
                                j += 2;
                                break;
                            }
                        }
                        // Stop at declaration keywords so we don't scan into function bodies
                        Tok::Ident(w)
                            if depth == 0
                                && matches!(
                                    w.as_str(),
                                    "function"
                                        | "async"
                                        | "const"
                                        | "let"
                                        | "var"
                                        | "class"
                                        | "default"
                                ) =>
                        {
                            break;
                        }
                        _ => {}
                    }
                    j += 1;
                }
                i = j.max(i + 1);
            }
            _ => {
                i += 1;
            }
        }
    }
    Ok(specs)
}

#[derive(Debug, Clone)]
enum Tok {
    Ident(String),
    Str(String),
    Punct(char),
    Op,
    Value,
}

/// Keywords after which `/` begins a RegExp literal rather than division.
fn is_regex_prefix_keyword(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "throw"
            | "case"
            | "delete"
            | "void"
            | "typeof"
            | "in"
            | "instanceof"
            | "of"
            | "new"
            | "yield"
            | "await"
            | "export"
            | "default"
            | "else"
            | "do"
    )
}

fn tokenize(src: &str, file_path: &str) -> ExtResult<Vec<Tok>> {
    tokenize_depth(src, file_path, 0)
}

const MAX_TEMPLATE_DEPTH: usize = 32;

fn tokenize_depth(src: &str, file_path: &str, depth: usize) -> ExtResult<Vec<Tok>> {
    if depth > MAX_TEMPLATE_DEPTH {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("template literal nesting exceeds limit in '{file_path}'"),
        ));
    }
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut can_start_regex = true;

    while i < bytes.len() {
        let b = bytes[i];
        // Whitespace
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("unterminated block comment in '{file_path}'"),
                ));
            }
            continue;
        }
        // RegExp literal `/pattern/flags` when `/` appears in expression-start position
        if b == b'/' && can_start_regex {
            i += 1;
            let mut in_class = false;
            let mut closed = false;
            while i < bytes.len() {
                let c = bytes[i];
                if c == b'\n' || c == b'\r' {
                    return Err(ExtError::new(
                        ExtErrorCode::InvalidManifest,
                        format!("unterminated regex literal in '{file_path}'"),
                    ));
                }
                if c == b'\\' {
                    // Escaped char inside regex (must not be newline or EOF)
                    i += 1;
                    if i >= bytes.len() || bytes[i] == b'\n' || bytes[i] == b'\r' {
                        return Err(ExtError::new(
                            ExtErrorCode::InvalidManifest,
                            format!("unterminated escape in regex literal in '{file_path}'"),
                        ));
                    }
                    let ch = src[i..].chars().next().unwrap_or('\0');
                    i += ch.len_utf8();
                    continue;
                }
                if c == b'[' {
                    in_class = true;
                    i += 1;
                    continue;
                }
                if c == b']' && in_class {
                    in_class = false;
                    i += 1;
                    continue;
                }
                if c == b'/' && !in_class {
                    i += 1;
                    closed = true;
                    break;
                }
                let ch = src[i..].chars().next().unwrap_or('\0');
                i += ch.len_utf8();
            }
            if !closed {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("unterminated regex literal in '{file_path}'"),
                ));
            }
            // Consume regex flags (ASCII letters)
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            out.push(Tok::Value);
            can_start_regex = false;
            continue;
        }
        // String literal ('...' or "...")
        if b == b'\'' || b == b'"' {
            let quote = b;
            i += 1;
            let mut val = String::new();
            let mut closed = false;
            while i < bytes.len() {
                let c = bytes[i];
                if c == b'\\' {
                    i += 1;
                    if i >= bytes.len() {
                        break;
                    }
                    match bytes[i] {
                        b'n' => {
                            val.push('\n');
                            i += 1;
                        }
                        b'r' => {
                            val.push('\r');
                            i += 1;
                        }
                        b't' => {
                            val.push('\t');
                            i += 1;
                        }
                        b'\\' => {
                            val.push('\\');
                            i += 1;
                        }
                        b'\'' => {
                            val.push('\'');
                            i += 1;
                        }
                        b'"' => {
                            val.push('"');
                            i += 1;
                        }
                        _ => {
                            let ch = src[i..].chars().next().unwrap_or('\0');
                            val.push(ch);
                            i += ch.len_utf8();
                        }
                    }
                    continue;
                }
                if c == quote {
                    i += 1;
                    closed = true;
                    break;
                }
                let ch = src[i..].chars().next().unwrap_or('\0');
                val.push(ch);
                i += ch.len_utf8();
            }
            if !closed {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("unterminated string literal in '{file_path}'"),
                ));
            }
            out.push(Tok::Str(val));
            can_start_regex = false;
            continue;
        }
        // Template literal (`...`) — safely bounds-checked, including nested `${ ... }`
        if b == b'`' {
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i < bytes.len() {
                        let ch = src[i..].chars().next().unwrap_or('\0');
                        i += ch.len_utf8();
                    }
                    continue;
                }
                if bytes[i] == b'`' {
                    i += 1;
                    closed = true;
                    break;
                }
                if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
                    i += 2;
                    let expr_start = i;
                    let mut brace_depth = 1usize;
                    while i < bytes.len() && brace_depth > 0 {
                        match bytes[i] {
                            b'{' => {
                                brace_depth += 1;
                                i += 1;
                            }
                            b'}' => {
                                brace_depth -= 1;
                                i += 1;
                            }
                            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                                i += 2;
                                while i < bytes.len() && bytes[i] != b'\n' {
                                    i += 1;
                                }
                            }
                            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                                i += 2;
                                while i + 1 < bytes.len()
                                    && !(bytes[i] == b'*' && bytes[i + 1] == b'/')
                                {
                                    i += 1;
                                }
                                i = (i + 2).min(bytes.len());
                            }
                            b'\'' | b'"' => {
                                let q = bytes[i];
                                i += 1;
                                while i < bytes.len() {
                                    if bytes[i] == b'\\' {
                                        i += 1;
                                        if i < bytes.len() {
                                            let ch = src[i..].chars().next().unwrap_or('\0');
                                            i += ch.len_utf8();
                                        }
                                        continue;
                                    }
                                    if bytes[i] == q {
                                        i += 1;
                                        break;
                                    }
                                    let ch = src[i..].chars().next().unwrap_or('\0');
                                    i += ch.len_utf8();
                                }
                            }
                            b'`' => {
                                // Skip nested backtick conservatively
                                i += 1;
                                while i < bytes.len() {
                                    if bytes[i] == b'\\' {
                                        i += 1;
                                        if i < bytes.len() {
                                            let ch = src[i..].chars().next().unwrap_or('\0');
                                            i += ch.len_utf8();
                                        }
                                        continue;
                                    }
                                    if bytes[i] == b'`' {
                                        i += 1;
                                        break;
                                    }
                                    let ch = src[i..].chars().next().unwrap_or('\0');
                                    i += ch.len_utf8();
                                }
                            }
                            _ => {
                                let ch = src[i..].chars().next().unwrap_or('\0');
                                i += ch.len_utf8();
                            }
                        }
                    }
                    if brace_depth != 0 {
                        return Err(ExtError::new(
                            ExtErrorCode::InvalidManifest,
                            format!("unterminated template expression in '{file_path}'"),
                        ));
                    }
                    let expr_end = i - 1;
                    let expr = &src[expr_start..expr_end];
                    out.extend(tokenize_depth(expr, file_path, depth + 1)?);
                    continue;
                }
                let ch = src[i..].chars().next().unwrap_or('\0');
                i += ch.len_utf8();
            }
            if !closed {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("unterminated template literal in '{file_path}'"),
                ));
            }
            out.push(Tok::Value);
            can_start_regex = false;
            continue;
        }
        // Numeric literal
        if b.is_ascii_digit() {
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_'))
            {
                i += 1;
            }
            out.push(Tok::Value);
            can_start_regex = false;
            continue;
        }
        // Identifier / keyword
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            let word = &src[start..i];
            can_start_regex = is_regex_prefix_keyword(word);
            out.push(Tok::Ident(word.to_string()));
            continue;
        }
        // Multi-char increment/decrement (`++`, `--`): value-adjacent
        if (b == b'+' && bytes.get(i + 1) == Some(&b'+'))
            || (b == b'-' && bytes.get(i + 1) == Some(&b'-'))
        {
            i += 2;
            out.push(Tok::Op);
            // Keep can_start_regex as-is (`x++ / 2` is division; `++ /` isn't valid)
            continue;
        }
        // Arrow `=>` allows regex after it
        if b == b'=' && bytes.get(i + 1) == Some(&b'>') {
            i += 2;
            out.push(Tok::Op);
            can_start_regex = true;
            continue;
        }
        // Structural punctuation
        if matches!(
            b,
            b'(' | b')' | b'{' | b'}' | b';' | b',' | b'.' | b'[' | b']'
        ) {
            let ch = b as char;
            i += 1;
            can_start_regex = matches!(ch, '(' | '{' | ';' | ',' | '[');
            out.push(Tok::Punct(ch));
            continue;
        }
        // Other operators (`=`, `?`, `:`, `!`, `&`, `|`, `^`, `~`, `+`, `-`, `*`, `%`, `<`, `>`, `/`)
        let ch = src[i..].chars().next().unwrap_or('\0');
        i += ch.len_utf8();
        out.push(Tok::Op);
        can_start_regex = true;
    }
    Ok(out)
}
