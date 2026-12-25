use super::HostIoCall;
use crate::{handlers::assets::{Journal, SessionFiles}, native_assets_ops::files::{FileHost, Output}};
use ba_core::dom::{Handle, ShimError};
use ba_protocol::{CommandError, ErrorCode};
use serde_json::{Value,json};
use std::path::Path;

fn invalid(message: impl Into<String>) -> CommandError { CommandError::new(ErrorCode::ValidationError,message) }

fn mesh(call: &HostIoCall<'_>) -> Result<Handle,CommandError> {
    let object = call.active_object.ok_or_else(|| invalid("Multires needs an active mesh object"))?;
    call.engine.ptr(object,"data").map_err(ShimError::command_error)?.ok_or_else(|| invalid("Multires needs mesh data"))
}

fn check_keys(call: &HostIoCall<'_>, allowed: &[&str]) -> Result<(),CommandError> {
    if let Some(key) = call.kwargs.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid(format!("unexpected keyword argument '{key}'")));
    }
    Ok(())
}

pub(super) fn save(call: &mut HostIoCall<'_>) -> Result<Value,CommandError> {
    check_keys(call,&["filepath","relative_path","modifier"])?;
    if call.kwargs.get("modifier").is_some_and(|name| !name.is_string()) { return Err(invalid("modifier must be a string")); }
    let relative = call.kwargs.get("relative_path").map_or(Ok(true),|value| value.as_bool().ok_or_else(|| invalid("relative_path must be a boolean")))?;
    let mesh = mesh(call)?;
    let Some(data) = call.engine.multires_external_bytes(mesh).map_err(ShimError::command_error)? else { return Ok(json!({"status":"CANCELLED"})); };
    let filepath = call.kwargs.get("filepath").and_then(Value::as_str).filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("filepath is required in background mode"))?;
    let expanded = crate::expand_path(filepath,&call.engine.file_path())?;
    let mut files = SessionFiles::new(Journal::Run(&mut *call.files),Some(call.jail));
    let path = files.destination(Path::new(&expanded))?;
    call.engine.transaction(|engine| {
        engine.multires_mark_external(mesh,&path.to_string_lossy(),relative)?;
        files.publish(vec![Output::bytes(path,data)]).map_err(|e| ShimError::invalid(e.message))
    }).map_err(ShimError::command_error)?;
    Ok(json!({"status":"FINISHED"}))
}

pub(super) fn pack(call: &mut HostIoCall<'_>) -> Result<Value,CommandError> {
    check_keys(call,&[])?;
    let mesh = mesh(call)?;
    let Some((path,resident)) = call.engine.multires_external_path(mesh).map_err(ShimError::command_error)? else {
        return Ok(json!({"status":"CANCELLED"}));
    };
    let data = if resident { None } else {
        let path = crate::expand_path(&path,&call.engine.file_path())?;
        let files = SessionFiles::new(Journal::Run(&mut *call.files),Some(call.jail));
        Some(files.read(Path::new(&path))?)
    };
    call.engine.multires_pack_external(mesh,data.as_deref()).map_err(ShimError::command_error)?;
    Ok(json!({"status":"FINISHED"}))
}
