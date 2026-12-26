//! Scene edits held by the script are published before the next host observes them.
use super::{rna, scope::{Run, with_run}};
use ba_core::dom::Result;
use psychoscript::{Args, Call, HostCtx, HostFunction, HostValue, Returned, Val};

type HostResult = std::result::Result<HostValue, HostValue>;

#[derive(Clone, Copy)]
pub(super) enum Boundary<'a> {
    Document,
    Rna(&'a str, &'a [HostValue]),
    ObjectLocation(f64),
    EditOperator,
}

pub(super) fn publish(run: &mut Run<'_>, boundary: Boundary<'_>) -> Result<()> {
    if !matches!(boundary, Boundary::EditOperator
        | Boundary::Rna("opcheck" | "fnrefuse" | "cwd" | "warn", _))
    {
        run.flush_edit_cage()?;
    }
    let Some((handle, path, index)) = run.engine.pending_keyframe_target() else { return Ok(()) };
    if let Boundary::ObjectLocation(id) = boundary
        && path == "location"
        && run.refs.record(id).ok() == Some(handle)
        && run.keyframe_value_is_held(handle, path, index)
    {
        return Ok(());
    }
    if let Boundary::Rna(name, args) = boundary {
        if matches!(name, "kf" | "root" | "info" | "opcheck" | "fnrefuse" | "cwd" | "warn") {
            return Ok(());
        }
        // These accesses neither change the Action binding nor read an unheld sample.
        let same_channel = matches!(name, "get" | "set" | "seti")
            && rna::number(args, 0).is_ok_and(|id| run.refs.record(id).ok() == Some(handle))
            && matches!(args.get(1), Some(HostValue::String(key)) if key.to_string_lossy() == path);
        if same_channel && (name != "get" || run.keyframe_value_is_held(handle, path, index)) {
            return Ok(());
        }
    }
    run.flush_keyframes()
}

fn invoke(
    boundary: Boundary<'_>,
    f: impl FnOnce() -> HostResult,
) -> HostResult {
    if let Some(Err(error)) = with_run(|run| publish(run, boundary)) {
        return Err(rna::thrown(&error));
    }
    f()
}

pub(super) fn sync(
    f: impl Fn(Vec<HostValue>, &Call) -> HostResult + Send + Sync + 'static,
) -> HostFunction {
    HostFunction::new(move |args, call| invoke(Boundary::Document, || f(args, call)))
}

pub(super) fn promise(
    f: impl Fn(Vec<HostValue>, &Call) -> HostResult + Send + Sync + 'static,
) -> HostFunction {
    HostFunction::new(move |args, call| {
        Returned::Pending(Box::pin(std::future::ready(invoke(Boundary::Document, || f(args, call)))))
    })
}

/// Metadata and VM-only helpers that cannot observe or mutate the document.
pub(super) fn pure(
    f: impl Fn(Vec<HostValue>, &Call) -> HostResult + Send + Sync + 'static,
) -> HostFunction {
    HostFunction::new(f)
}

pub(super) fn pure_direct(
    f: impl for<'a> Fn(&mut HostCtx<'a>, Args<'a>) -> std::result::Result<Val<'a>, Val<'a>> + Send + Sync + 'static,
) -> HostFunction {
    HostFunction::direct(f)
}

/// The operator path classifies its already parsed arguments before publishing.
pub(super) fn operator() -> HostFunction {
    HostFunction::new(|args, _| super::ops::call(args))
}

pub(super) fn rna(
    name: &'static str,
    f: impl Fn(Vec<HostValue>) -> HostResult + Send + Sync + 'static,
) -> HostFunction {
    HostFunction::new(move |args, _| {
        if let Some(Err(error)) = with_run(|run| publish(run, Boundary::Rna(name, &args))) {
            return Err(rna::thrown(&error));
        }
        f(args)
    })
}

pub(super) fn direct(
    f: impl for<'a> Fn(&mut HostCtx<'a>, Args<'a>) -> std::result::Result<Val<'a>, Val<'a>> + Send + Sync + 'static,
) -> HostFunction {
    direct_with_boundary(|_| Boundary::Document, f)
}

pub(super) fn direct_location(
    f: impl for<'a> Fn(&mut HostCtx<'a>, Args<'a>) -> std::result::Result<Val<'a>, Val<'a>> + Send + Sync + 'static,
) -> HostFunction {
    direct_with_boundary(
        |args| args.get(0).as_f64().map_or(Boundary::Document, Boundary::ObjectLocation),
        f,
    )
}

fn direct_with_boundary(
    classify: impl for<'a> Fn(&Args<'a>) -> Boundary<'static> + Send + Sync + 'static,
    f: impl for<'a> Fn(&mut HostCtx<'a>, Args<'a>) -> std::result::Result<Val<'a>, Val<'a>> + Send + Sync + 'static,
) -> HostFunction {
    HostFunction::direct(move |ctx, args| {
        if let Some(Err(error)) = with_run(|run| publish(run, classify(&args))) {
            return Err(ctx.error(&error.message));
        }
        f(ctx, args)
    })
}
