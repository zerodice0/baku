//! The `problems` block commands attach to a result. The scene commands themselves are
//! `crate::native_core_ops::scene`.

use serde_json::{Value, json};

/// The `problems` block of a result: counts by severity and up to 3 of the most severe, those
/// with a fix first; None when there are none.
pub(crate) fn problems(issues: Vec<Value>, more: Option<&str>) -> Option<Value> {
    summarize(None, issues, more)
}

#[cfg(feature = "script")]
pub(crate) fn merge_problems(previous: Option<Value>, issues: Vec<Value>) -> Option<Value> {
    summarize(previous, issues, None)
}

fn summarize(previous: Option<Value>, mut issues: Vec<Value>, more: Option<&str>) -> Option<Value> {
    if issues.is_empty() && previous.is_none() {
        return None;
    }
    let rank = |issue: &Value| match issue["severity"].as_str() {
        Some("error") => 0,
        Some("warning") => 1,
        _ => 2,
    };
    let count = |r: u8, key: &str| {
        previous.as_ref().and_then(|p| p[key].as_u64()).unwrap_or(0) as usize
            + issues.iter().filter(|i| rank(i) == r).count()
    };
    let (errors, warnings, info) = (count(0, "errors"), count(1, "warnings"), count(2, "info"));
    if let Some(top) = previous.and_then(|mut p| p["top"].take().as_array().cloned()) {
        issues.extend(top);
    }
    issues.sort_by_key(|issue| (rank(issue), issue.get("fix_hint").is_none()));
    // Notes (info) only lead when there is nothing worse.
    let shown = if errors + warnings > 0 {
        errors + warnings
    } else {
        info
    };
    let mut block = json!({
        "errors": errors,
        "warnings": warnings,
        "info": info,
        "top": issues.iter().take(shown.min(3)).collect::<Vec<_>>(),
    });
    if let Some(more) = more {
        block["more"] = json!(more);
    }
    Some(block)
}
