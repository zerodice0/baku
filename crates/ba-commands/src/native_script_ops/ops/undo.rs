use super::{Op, Rna, Targets};
use ba_core::dom::{NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "ed.undo_push", keys: &["message"], poll: |_, _, _| true, run: push },
    Op {
        id: "ed.undo", keys: &[], poll: |e, _, _| e.editor_undo_available(false),
        run: |e, _, _, _| step(e, false),
    },
    Op {
        id: "ed.redo", keys: &[], poll: |e, _, _| e.editor_undo_available(true),
        run: |e, _, _, _| step(e, true),
    },
];

fn push(e: &mut NativeEngine, kw: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if kw.get("message").is_some_and(|v| !v.is_string()) {
        return Err(ShimError::value("'message' expects a string"));
    }
    e.editor_undo_push()?;
    Ok("FINISHED")
}

fn step(e: &mut NativeEngine, redo: bool) -> Rna<&'static str> {
    Ok(if e.editor_undo_step(redo)? { "FINISHED" } else { "CANCELLED" })
}
