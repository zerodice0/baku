//! Structured, self-teaching diagnostics with Damerau-Levenshtein matching.
use anyhow::Error;
use std::fmt;

/// A shape failure with a stable code independent of its human-readable message.
#[derive(Debug)]
pub struct Diagnostic {
    pub code: Box<str>,
    message: String,
}

impl Diagnostic {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }

    pub fn fix_hint(&self) -> Option<&str> {
        self.message.split_once(" | fix: ").map(|(_, hint)| hint)
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Diagnostic {}

/// Optimal string alignment (restricted Damerau-Levenshtein) distance.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_ascii_lowercase().chars().collect();
    let b: Vec<char> = b.to_ascii_lowercase().chars().collect();
    let (n, m) = (a.len(), b.len());
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut prev2 = vec![0usize; m + 1];
    let mut prev1: Vec<usize> = (0..=m).collect();
    let mut curr = vec![0usize; m + 1];
    for i in 1..=n {
        curr[0] = i;
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (prev1[j] + 1).min(curr[j - 1] + 1).min(prev1[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(prev2[j - 2] + 1);
            }
            curr[j] = best;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }
    prev1[m]
}

/// Return up to `limit` closest candidates normalized for case and underscores.
pub fn nearest<'a>(input: &str, candidates: &[&'a str], limit: usize) -> Vec<&'a str> {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| !matches!(c, '_' | '-' | ' '))
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    let needle = norm(input);
    if needle.is_empty() {
        return Vec::new();
    }
    let max_dist = (needle.len() / 2).clamp(2, 5);
    let allow_sub = needle.len() >= 3;
    let mut scored: Vec<(usize, &str)> = candidates
        .iter()
        .copied()
        .filter_map(|cand| {
            let nc = norm(cand);
            let d = edit_distance(&needle, &nc);
            (d <= max_dist || (allow_sub && nc.contains(&needle))).then_some((d, cand))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().take(limit).map(|(_, s)| s).collect()
}

/// `message, got X | fix: what to pass, such as an example`.
pub fn err(code: &str, message: impl AsRef<str>, got: Option<&str>, help: impl AsRef<str>, fix: Option<&str>) -> Error {
    let mut out = message.as_ref().replace('\n', " ");
    if let Some(g) = got {
        out.push_str(", got ");
        out.push_str(g);
    }
    let help = help.as_ref();
    if !help.is_empty() {
        out.push_str(" | fix: ");
        out.push_str(&help.replace('\n', " "));
    }
    if let Some(example) = fix.filter(|s| !s.is_empty()) {
        out.push_str(if help.is_empty() { " | fix: " } else { ", " });
        out.push_str("such as ");
        out.push_str(&example.replace('\n', " "));
    }
    Diagnostic::new(code, out).into()
}

pub fn unknown(code: &str, kind: &str, got: &str, valid: &[&str], fix_fmt: impl Fn(&str) -> String) -> Error {
    let fix = nearest(got, valid, 1).first().map(|h| fix_fmt(h));
    err(
        code,
        format!("{kind} \"{got}\" does not exist"),
        None,
        format!("use one of {}", valid.join(", ")),
        fix.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_ranks_transpositions_and_typos() {
        let presets = ["brass", "brushed_brass", "bronze", "walnut", "chrome"];
        assert_eq!(nearest("brazz", &presets, 3)[0], "brass");
        assert_eq!(nearest("brushedbrass", &presets, 3)[0], "brushed_brass");
        assert_eq!(nearest("chorme", &presets, 3)[0], "chrome");
    }
}
