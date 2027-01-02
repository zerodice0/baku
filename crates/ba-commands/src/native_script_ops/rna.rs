//! `D` and `C`: the document as the program sees it. Each host function below is one step on the
//! engine (read a property, follow a pointer, list a collection, write a value); the JavaScript
//! in `bpy.js` builds bpy's objects over them. A write is checked by the engine and fails with
//! the code a program branches on (`RNA_LINKED`, `RNA_DRIVEN`, `RNA_RANGE`, `RNA_VALUE`,
//! `RNA_READ_ONLY`, `RNA_REMOVED`) before any byte of the document changes.

use super::scope::{Refs, Run, with_run};
use ba_core::dom::{BA_ERR_NOT_FOUND, Handle, Kind, RnaRef, RnaValue, ShimError};
use ba_protocol::{CommandError, ErrorCode};
use psychoscript::{Args, HostCtx, HostError, HostValue, Val};
use serde_json::{Value, json};

pub(super) mod apidata;
mod preferences;
mod project;
pub(crate) mod animation;
mod apimesh;
mod geometry;
mod grease_pencil;
mod library;
pub(super) mod mesh_edit;
mod modifiers;
pub(super) mod render;
pub(super) mod file_exr;
pub(super) mod vse;
mod freestyle;
mod particles;
mod xr;

type Host = Result<HostValue, HostValue>;
type Rna<T> = Result<T, ShimError>;

fn thrown_message(error: &ShimError) -> std::borrow::Cow<'_, str> {
    if error.kind == ba_core::dom::RNA_REMOVED && !error.message.starts_with("StructRNA of type ") {
        format!(
            "StructRNA has been removed ({}): the data-block was removed or its file replaced",
            error.message
        ).into()
    } else {
        error.message.as_str().into()
    }
}

/// A failed engine call as the Error the program catches, with the failure's code.
pub(super) fn thrown(error: &ShimError) -> HostValue {
    let message = thrown_message(error).into_owned();
    let value = match error.kind {
        ba_core::dom::RNA_TYPE => HostError::named("TypeError", message),
        ba_core::dom::RNA_CALL => HostError::new(message).with_field("name", "RuntimeError"),
        ba_core::dom::RNA_INDEX => HostError::new(message).with_field("name", "IndexError"),
        ba_core::dom::RNA_READ_ONLY => HostError::new(message).with_field("name", "AttributeError"),
        _ => HostError::new(message),
    };
    HostValue::Error(Box::new(value.with_field("code", error.kind)))
}

pub(super) fn not_serving(name: &str) -> HostValue {
    HostValue::Error(Box::new(HostError::new(format!(
        "{name}: the session is no longer serving this script"
    ))))
}

/// A failed command as the Error the program catches: the command's code, hint and details.
pub(super) fn command_thrown(cmd: &str, error: &CommandError) -> HostValue {
    let message = format!("{cmd}: {}", error.message);
    let mut thrown = if cmd.starts_with("bpy.ops.")
        && error.code == ErrorCode::ValidationError
        && error.details.as_ref().is_some_and(|details| details.get("unsupported").is_some())
    {
        HostError::named("TypeError", message)
    } else {
        HostError::new(message)
    }
        .with_field("code", error.code.as_str())
        .with_field("retryable", error.code.is_retryable())
        .with_field("command", cmd);
    if let Some(hint) = &error.fix_hint {
        thrown = thrown.with_field("fix_hint", hint.as_str());
    }
    if let Some(details) = &error.details {
        thrown = thrown.with_field("details", HostValue::from_json(details));
    }
    HostValue::Error(Box::new(thrown))
}

/// A refusal of the run's policy, thrown where the program asked.
pub(super) fn refused(run: &mut Run<'_>, error: CommandError) -> HostValue {
    let code = if error.details.as_ref().and_then(|details| details["code"].as_str()) == Some("RNA_DENIED") {
        "RNA_DENIED"
    } else {
        error.code.as_str()
    };
    let mut thrown = HostError::new(error.message.clone()).with_field("code", code);
    if let Some(hint) = &error.fix_hint {
        thrown = thrown.with_field("fix_hint", hint.as_str());
    }
    if let Some(details) = &error.details {
        thrown = thrown.with_field("details", HostValue::from_json(details));
    }
    run.stats.last_error = Some((error.message.clone(), error));
    HostValue::Error(Box::new(thrown))
}

/// Run one engine step for the program.
fn step<T>(name: &str, f: impl FnOnce(&mut Run<'_>) -> Rna<T>) -> Result<T, HostValue> {
    match with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        f(run).map_err(|error| thrown(&removed_context(run, error)))
    }) {
        Some(result) => result,
        None => Err(not_serving(name)),
    }
}

fn removed_context(run: &Run<'_>, mut error: ShimError) -> ShimError {
    if error.kind == ba_core::dom::RNA_REMOVED
        && let Some(command) = run.replaced.as_ref().and_then(|v| v["command"].as_str())
    {
        error.message.push_str(&format!("; {command} replaced the document, re-read the data-block from bpy.context or bpy.data"));
    }
    error
}

fn step_vm<'a>(
    cx: &mut HostCtx<'a>,
    f: impl FnOnce(&mut HostCtx<'a>, &mut Run<'_>) -> Rna<Val<'a>>,
) -> Result<Val<'a>, Val<'a>> {
    step_vm_publish(cx, None, f)
}

fn step_vm_publish<'a>(
    cx: &mut HostCtx<'a>,
    boundary: Option<super::host::Boundary<'_>>,
    f: impl FnOnce(&mut HostCtx<'a>, &mut Run<'_>) -> Rna<Val<'a>>,
) -> Result<Val<'a>, Val<'a>> {
    with_run(|run| {
        if let Some(boundary) = boundary {
            super::host::publish(run, boundary).map_err(|error| cx.error(&error.message))?;
        }
        if run.cancelled() {
            return Err(cx.error("script.run cancelled"));
        }
        f(cx, run).map_err(|error| {
            let error = removed_context(run, error);
            let thrown = cx.error(&thrown_message(&error));
            let code = cx.string(error.kind);
            let _ = cx.set(thrown, "code", code);
            thrown
        })
    }).unwrap_or_else(|| Err(cx.error("D: the session is no longer serving this script")))
}

fn vm_number(args: &Args<'_>, index: usize) -> Rna<f64> {
    args.get(index).as_f64()
        .ok_or_else(|| ShimError::rna_type(format!("expected a number as argument {}", index + 1)))
}

fn object_name<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let handle = run.refs.record(vm_number(&args, 0)?)?;
        let reference = RnaRef::Record(handle);
        let value = run.engine.value(handle).map_err(|e| at(run, &reference, "name", e))?;
        Ok(cx.string(value.id_name()))
    })
}

fn object_type<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    read_object_type(cx, args.get(0))
}

fn read_object_type<'a>(cx: &mut HostCtx<'a>, id: Val<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm_publish(cx, Some(super::host::Boundary::Document), |cx, run| {
        let id = id.as_f64().ok_or_else(|| ShimError::rna_type("expected a number as argument 1"))?;
        if let Some((_, Some(ty))) = run.refs.object_columns(run.engine, id) {
            return Ok(cx.string(ba_blend::scene::ObjectType::from_raw(ty).as_str()));
        }
        let handle = run.refs.record(id)?;
        let value = run.engine.value(handle).map_err(|error| at(run, &RnaRef::Record(handle), "type", error))?;
        Ok(cx.string(object_rna_type(&mut run.refs, value).as_str()))
    })
}

fn object_rna_type(refs: &mut Refs, value: ba_blend::Value<'_>) -> ba_blend::scene::ObjectType {
    let raw = refs.object_layout(value).object_type
        .map_or_else(|| value.int("type") as i16, |pos| value.uint_at(pos, 2) as i16);
    ba_blend::scene::ObjectType::from_raw(raw)
}

fn object_data<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |_, run| {
        let handle = run.refs.record(vm_number(&args, 0)?)?;
        let data = run.engine.ptr(handle, "data").map_err(|error| at(run, &RnaRef::Record(handle), "data", error))?;
        Ok(data.map_or(Val::null(), |data| {
            let typed = run.engine.value(data).is_ok_and(|value| value.ty() == "Mesh");
            let tag = if typed { 2. } else { 0. };
            let id = run.refs.intern_known(RnaRef::Record(data), if typed { "Mesh" } else { "" });
            Val::num(id + tag * REF_TAG)
        }))
    })
}

fn object_location<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    read_object_location(cx, args.get(0), args.get(1).as_f64().unwrap_or(-1.) as i32, args.get(2))
}

fn read_object_location<'a>(
    cx: &mut HostCtx<'a>, handle: Val<'a>, index: i32, template: Val<'a>,
) -> Result<Val<'a>, Val<'a>> {
    use super::host::Boundary;
    let id = handle.as_f64();
    let boundary = id.map_or(Boundary::Document, Boundary::ObjectLocation);
    let value = step_vm_publish(cx, Some(boundary), |cx, run| {
        let id = id.ok_or_else(|| ShimError::rna_type("expected a number as argument 1"))?;
        let stamp = || Refs::location_stamp(run.engine);
        if let Some((row, _)) = run.refs.object_columns(run.engine, id)
            && row[0].is_finite()
        {
            return Ok(match index {
                -2 => Val::undefined(),
                0..=2 => vm_float(row[index as usize]),
                _ => cx.array(&row.map(vm_float)),
            });
        }
        if index == 0
            && let Some((previous, revision, file, x)) = run.refs.location_x_probe.take()
            && previous == id && (revision, file) == stamp()
        {
            return Ok(vm_float(x));
        }
        if index == -2 {
            run.refs.location_x_probe = None;
        }
        let handle = run.refs.record(id)?;
        let reference = RnaRef::Record(handle);
        let value = run.engine.value(handle).map_err(|error| at(run, &reference, "location", error))?;
        let component = if index == -2 { 0 } else { index };
        let layout = run.refs.object_layout(value);
        if let Some(loc) = layout.location
            && layout.animation.is_some_and(|pos| value.ptr_at(pos) == 0)
        {
            let read = |i| f32::from_bits(value.u32_at(loc + i * 4));
            return Ok(match index {
                -2 if read(0).is_finite() => {
                    let (revision, file) = stamp();
                    run.refs.location_x_probe = Some((id, revision, file, read(0)));
                    Val::undefined()
                }
                0..=2 => vm_float(read(index as usize)),
                _ => cx.array(&[vm_float(read(0)), vm_float(read(1)), vm_float(read(2))]),
            });
        }
        if let Some(loc) = value.field("loc").filter(|_| {
            value.ptr("adt") == 0 || ((0..=2).contains(&component)
                && run.keyframe_value_is_held(handle, "location", component)
                && (index != -2 || value.floats::<3>("loc")[0].is_finite()))
        }) {
            let row = loc.floats::<3>("");
            return Ok(match index {
                -2 if row[0].is_finite() => Val::undefined(),
                0..=2 => vm_float(row[index as usize]),
                _ => cx.array(&row.map(vm_float)),
            });
        }
        let original = run.engine.get_json(handle, "location")
            .map_err(|error| at(run, &reference, "location", error))?;
        let row = animated(run, handle, "location", original);
        let row = row.as_array().ok_or_else(|| ShimError::value("Object.location is not a vector"))?;
        Ok(match index {
            -2 if row.first().is_some_and(Value::is_number) => Val::undefined(),
            0..=2 => row.get(index as usize).and_then(Value::as_f64).map_or(Val::null(), Val::num),
            _ => cx.array(&row.iter().map(|v| v.as_f64().map_or(Val::null(), Val::num)).collect::<Vec<_>>()),
        })
    })?;
    if value.is_undefined() && !template.is_undefined() {
        return cx.clone_with_number(template, "__o", id.unwrap());
    }
    Ok(value)
}

const WRAPPER_INTERNALS: u32 = u32::MAX;

fn object_get<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    if args.get(1).as_bool() == Some(false) {
        match cx.with_str(args.get(0), |key| match key {
            "location" => 1,
            "type" => 2,
            "__eval" | "__temporary_mesh" | "then" | "toJSON" => 3,
            _ => 0,
        }) {
            Some(1) => {
                if let Some(template) = cx.weak_object(WRAPPER_INTERNALS, 1) {
                    let handle = cx.get(args.this(), "__h")?;
                    return read_object_location(cx, handle, -2, template);
                }
            }
            Some(2) => {
                let handle = cx.get(args.this(), "__h")?;
                return read_object_type(cx, handle);
            }
            Some(3) => return Ok(Val::undefined()),
            _ => {}
        }
    }
    let fallback = cx.weak_object(WRAPPER_INTERNALS, 0).ok_or_else(|| cx.error("missing Object RNA getter"))?;
    cx.call(fallback, args.this(), &[args.get(0), args.get(1)])
}

fn location_component<'a, const INDEX: i32>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let handle = cx.get(args.this(), "__o")?;
    read_object_location(cx, handle, INDEX, Val::undefined())
}

fn object_matrix_world<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let handle = run.refs.record(vm_number(&args, 0)?)?;
        let original = args.get(2).as_bool() != Some(true);
        let columns = if original && let Some(matrix) = run.engine.transform_original_matrix(handle) {
            matrix
        } else {
            evaluated_world(run, handle)
                .map_err(|e| at(run, &RnaRef::Record(handle), "matrix_world", e))?
        };
        if args.get(1).as_bool() == Some(true) {
            return Ok(if columns[0].is_finite() {
                Val::undefined()
            } else {
                cx.array(&columns.map(vm_float))
            });
        }
        if let Some(index) = args.get(1).as_f64() {
            return Ok(columns.get(index as usize).map_or(Val::undefined(), |&value| {
                Val::num(if value.is_finite() { f64::from(value) } else { 0. })
            }));
        }
        let mut bytes = [0; 64];
        for (dst, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(columns) {
            *dst = (if value.is_finite() { value } else { 0. }).to_le_bytes();
        }
        Ok(cx.new_bytes(&bytes))
    })
}

/// An Action edited without a new evaluation still poses its objects as it was before.
fn evaluated_world(run: &Run<'_>, object: ba_core::dom::Handle) -> Rna<[f32; 16]> {
    let mut owner = (!run.pending_actions.is_empty()).then_some(object);
    while let Some(handle) = owner {
        if let Some(ad) = run.engine.ptr(handle, "adt")?
            && let Some(action) = run.engine.ptr(ad, "action")?
            && let Some((previous, _)) = run.pending_actions.get(&action.owner())
        {
            if let Some(columns) = run.engine.object_world_matrix_before(previous, object)? {
                return Ok(columns);
            }
            break;
        }
        owner = run.engine.ptr(handle, "parent")?;
    }
    run.engine.object_world_matrix(object)
}

pub(super) fn number(args: &[HostValue], index: usize) -> Rna<f64> {
    match args.get(index) {
        Some(HostValue::Number(n)) => Ok(*n),
        _ => Err(ShimError::rna_type(format!(
            "expected a number as argument {}",
            index + 1
        ))),
    }
}

fn text(args: &[HostValue], index: usize) -> Rna<String> {
    Ok(text_ref(args, index)?.into_owned())
}

fn text_ref(args: &[HostValue], index: usize) -> Rna<std::borrow::Cow<'_, str>> {
    match args.get(index) {
        Some(HostValue::String(s)) => Ok(s.to_string_lossy()),
        _ => Err(ShimError::rna_type(format!(
            "expected a string as argument {}",
            index + 1
        ))),
    }
}

fn optional_text(args: &[HostValue], index: usize) -> Option<String> {
    match args.get(index) {
        Some(HostValue::String(s)) => Some(s.to_string_lossy().into_owned()),
        _ => None,
    }
}

/// The reference a wrapper argument stands for: `{__r: n}`.
fn reference_of(run: &Run<'_>, value: Option<&HostValue>) -> Rna<Option<RnaRef>> {
    match value {
        None | Some(HostValue::Undefined | HostValue::Null) => Ok(None),
        Some(value) => match value.get("__r") {
            Some(HostValue::Number(id)) => run.refs.get(*id).map(Some),
            _ => Err(ShimError::rna_type("expected a data-block")),
        },
    }
}

fn record_of(run: &Run<'_>, value: Option<&HostValue>) -> Rna<Handle> {
    match reference_of(run, value)? {
        Some(RnaRef::Record(handle)) => Ok(handle),
        _ => Err(ShimError::rna_type("expected a data-block")),
    }
}

pub(super) fn number_json(n: f64) -> Value {
    if n.fract() == 0. && n.abs() < 9.0e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// A program value as JSON for the engine. A non-finite number is refused here: it has no JSON
/// and would otherwise reach the document as null.
pub(super) fn to_json(value: &HostValue) -> Rna<Value> {
    Ok(match value {
        HostValue::Undefined | HostValue::Null => Value::Null,
        HostValue::Bool(b) => json!(b),
        HostValue::Number(n) => {
            if !n.is_finite() {
                return Err(ShimError::value("non-finite number"));
            }
            number_json(*n)
        }
        HostValue::String(s) => json!(s.to_string_lossy()),
        HostValue::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| item.as_ref().map_or(Ok(Value::Null), to_json))
                .collect::<Rna<_>>()?,
        ),
        HostValue::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(_, value)| !matches!(value, HostValue::Undefined))
                .map(|(key, value)| Ok((key.to_string_lossy().into_owned(), to_json(value)?)))
                .collect::<Rna<_>>()?,
        ),
        HostValue::Bytes(bytes) | HostValue::Buffer(bytes) => {
            Value::Array(bytes.iter().map(|byte| json!(byte)).collect())
        }
        HostValue::TypedArray(array) => Value::Array(
            array
                .values()
                .into_iter()
                .map(|n| {
                    if n.is_finite() {
                        Ok(number_json(n))
                    } else {
                        Err(ShimError::value("non-finite number"))
                    }
                })
                .collect::<Rna<_>>()?,
        ),
        _ => {
            return Err(ShimError::value(
                "expected a number, string, boolean or array",
            ));
        }
    })
}

fn wrap(run: &mut Run<'_>, reference: RnaRef) -> HostValue {
    let collection = !matches!(
        reference,
        RnaRef::Record(_) | RnaRef::Data | RnaRef::Context
    );
    let id = run.refs.intern(reference);
    HostValue::object([
        ("__r", HostValue::Number(id)),
        ("c", HostValue::Bool(collection)),
    ])
}

fn wrap_record(run: &mut Run<'_>, handle: Handle) -> HostValue {
    HostValue::Number(run.refs.intern(RnaRef::Record(handle)))
}

fn vm_float<'a>(value: f32) -> Val<'a> {
    if value.is_finite() { Val::num(f64::from(value)) } else { Val::null() }
}

fn float_value(value: f32) -> HostValue {
    if value.is_finite() {
        HostValue::Number(f64::from(value))
    } else {
        HostValue::Null
    }
}

/// The name bpy gives a record's type.
pub(super) fn type_name(sdna: &str) -> String {
    match sdna {
        "Lamp" => "Light".into(),
        "VFont" => "VectorFont".into(),
        ty if vse::type_name(ty).is_some() => vse::type_name(ty).unwrap().into(),
        "bArmature" => "Armature".into(),
        "bAction" => "Action".into(),
        "bActionGroup" => "ActionGroup".into(),
        "bNodeTree" => "NodeTree".into(),
        "bNode" => "Node".into(),
        "bNodeSocket" => "NodeSocket".into(),
        "bNodeLink" => "NodeLink".into(),
        "bNodePanelState" => "NodePanelState".into(),
        "bConstraint" => "Constraint".into(),
        "bPose" => "Pose".into(),
        "bDopeSheet" => "DopeSheet".into(),
        "bPoseChannel" => "PoseBone".into(),
        "ChannelDriver" => "Driver".into(),
        "DriverVar" => "DriverVariable".into(),
        "ClothSimSettings" => "ClothSettings".into(),
        "ClothCollSettings" => "ClothCollisionSettings".into(),
        "bDeformGroup" => "VertexGroup".into(),
        "TimeMarker" => "TimelineMarker".into(),
        "Tex" => "Texture".into(),
        "MetaElem" => "MetaElement".into(),
        "CameraBGImage" => "CameraBackgroundImage".into(),
        "VPaint" => "VertexPaint".into(),
        "ImagePaintSettings" => "ImagePaint".into(),
        "GP_Interpolate_Settings" => "GPencilInterpolateSettings".into(),
        "GP_Sculpt_Guide" => "GPencilSculptGuide".into(),
        "bMotionPath" => "MotionPath".into(),
        "CharInfo" => "TextCharacterFormat".into(),
        "KS_Path" => "KeyingSetPath".into(),
        "ImageTile" => "UDIMTile".into(),
        "PreviewImage" => "ImagePreview".into(),
        "bGPdata" => "Annotation".into(),
        "bSound" => "Sound".into(),
        "bScreen" => "Screen".into(),
        "ScrArea" => "Area".into(),
        "ARegion" => "Region".into(),
        "ViewLayerAOV" => "AOV".into(),
        "ViewLayerLightgroup" => "Lightgroup".into(),
        "View3D" => "SpaceView3D".into(),
        "SpaceFile" => "SpaceFileBrowser".into(),
        "SpaceImage" => "SpaceImageEditor".into(),
        "SpaceNode" => "SpaceNodeEditor".into(),
        "SpaceText" => "SpaceTextEditor".into(),
        "SpaceSeq" => "SpaceSequenceEditor".into(),
        "SpaceClip" => "SpaceClipEditor".into(),
        "SpaceGraph" | "SpaceIpo" => "SpaceGraphEditor".into(),
        "SpaceAction" => "SpaceDopeSheetEditor".into(),
        "SpaceNla" => "SpaceNLA".into(),
        "SpaceOops" => "SpaceOutliner".into(),
        "SpaceButs" => "SpaceProperties".into(),
        "SpaceUserPref" => "SpacePreferences".into(),
        "SpaceLink" => "Space".into(),
        "bNodeTreePath" => "NodeTreePath".into(),
        "wmWindow" => "Window".into(),
        "wmWindowManager" => "WindowManager".into(),
        "KeyBlock" => "ShapeKey".into(),
        "Nurb" => "Spline".into(),
        "SoftBody" => "SoftBodySettings".into(),
        "MTex" => "ParticleSettingsTextureSlot".into(),
        "RigidBodyOb" => "RigidBodyObject".into(),
        "RigidBodyCon" => "RigidBodyConstraint".into(),
        "PartDeflect" => "FieldSettings".into(),
        other if other.ends_with("ModifierData") => "Modifier".into(),
        other => other.into(),
    }
}

fn context_mode(run: &Run<'_>) -> String {
    let Some(active) = run.engine.active_object() else {
        return "OBJECT".into();
    };
    let mode = run.object_mode(active);
    match mode {
        "OBJECT" => "OBJECT".into(),
        "EDIT" => match run.engine.value(active).map_or(0, |v| v.int("type")) {
            1 => "EDIT_MESH".into(),
            2 => "EDIT_CURVE".into(),
            3 => "EDIT_SURFACE".into(),
            4 => "EDIT_TEXT".into(),
            5 => "EDIT_METABALL".into(),
            22 => "EDIT_LATTICE".into(),
            25 => "EDIT_ARMATURE".into(),
            30 => "EDIT_GREASE_PENCIL".into(),
            _ => "EDIT".into(),
        },
        "VERTEX_PAINT" => "PAINT_VERTEX".into(),
        "WEIGHT_PAINT" => "PAINT_WEIGHT".into(),
        "TEXTURE_PAINT" => "PAINT_TEXTURE".into(),
        other => other.into(),
    }
}

fn constraint_type_name(sdna: &str) -> &str {
    match sdna {
        "bRotLimitConstraint" => "LimitRotationConstraint",
        "bLocLimitConstraint" => "LimitLocationConstraint",
        "bSizeLimitConstraint" => "LimitScaleConstraint",
        "bRotateLikeConstraint" => "CopyRotationConstraint",
        "bLocateLikeConstraint" => "CopyLocationConstraint",
        "bSizeLikeConstraint" => "CopyScaleConstraint",
        "bLockTrackConstraint" => "LockedTrackConstraint",
        "bDampTrackConstraint" => "DampedTrackConstraint",
        "bDistLimitConstraint" => "LimitDistanceConstraint",
        "bMinMaxConstraint" => "FloorConstraint",
        "bTransLikeConstraint" => "CopyTransformsConstraint",
        "bSameVolumeConstraint" => "MaintainVolumeConstraint",
        _ => sdna.strip_prefix('b').unwrap_or(sdna),
    }
}

fn typed_name(run: &Run<'_>, reference: &RnaRef) -> String {
    match reference {
        RnaRef::Data => "BlendData".into(),
        RnaRef::Context => "Context".into(),
        RnaRef::Record(handle) => run
            .engine
            .value(*handle)
            .map_or_else(|_| "Struct".into(), |value| {
                if value.ty() == "Curve" {
                    let kind = value.field("ob_type").or_else(|| value.field("type")).map(|v| v.int(""));
                    if kind == Some(4) { return "TextCurve".into(); }
                    if kind == Some(3) { return "SurfaceCurve".into(); }
                }
                if value.ty()=="bNodeTree" {
                    let idname=value.string("idname");
                    if matches!(idname,"ShaderNodeTree"|"GeometryNodeTree"|"CompositorNodeTree"|"TextureNodeTree") {return idname.to_owned();}
                }
                if value.ty() == "bConstraint" && let Some(data) = value.follow("data") {
                    return constraint_type_name(data.ty()).to_owned();
                }
                type_name(value.ty())
            }),
        RnaRef::Ids(kind) => format!("BlendData{kind:?}s"),
        RnaRef::Children(_, key) => format!("{key} collection"),
        RnaRef::Selected => "selected_objects collection".into(),
    }
}

/// `Type.key: message`, the form bpy's own property errors take.
fn at(run: &Run<'_>, reference: &RnaRef, key: &str, mut error: ShimError) -> ShimError {
    if error.kind == ba_core::dom::RNA_REMOVED && let RnaRef::Record(h) = reference
        && let Some(name) = run.refs.record_name(*h)
    {
        error.message = format!("StructRNA of type {name} has been removed");
        return error;
    }
    // The engine names the property alone for these: say what was wrong with the write.
    let property_only = error.message == key || error.message.ends_with(&format!(".{key}"));
    if property_only && error.kind == ba_core::dom::RNA_READ_ONLY {
        error.message = format!(
            "bpy_struct: attribute \"{key}\" from \"{}\" is read-only",
            typed_name(run, reference)
        );
        return error;
    }
    let reason = if property_only {
        match error.kind {
            ba_core::dom::RNA_RANGE => "the value is outside the property's range".to_owned(),
            ba_core::dom::RNA_VALUE => "the value is not one the property takes".to_owned(),
            _ => error.message,
        }
    } else {
        error.message
    };
    error.message = format!("{}.{key}: {reason}", typed_name(run, reference));
    error
}

fn root(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = RnaRef::root(number(&args, 0)? as i32)?;
        Ok(HostValue::Number(run.refs.intern(reference)))
    })
}

/// What a reference is: `{k: "data" | "context" | "coll" | "rec", t: type, of: kind, owner?: parent type}`.
fn info(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        if matches!(args.get(1), Some(HostValue::Bool(true)))
            && let RnaRef::Record(handle) = reference
            && run.engine.value(handle)?.ty() == "Object"
        {
            run.refs.intern_known(RnaRef::Record(handle), "Object");
            return Ok(HostValue::from("Object"));
        }
        let (kind, of) = match &reference {
            RnaRef::Data => ("data", String::new()),
            RnaRef::Context => ("context", String::new()),
            RnaRef::Record(handle) => {
                // A stale handle says so here, at the first use.
                run.engine.value(*handle)?;
                ("rec", String::new())
            }
            RnaRef::Ids(kind) => ("coll", format!("{kind:?}")),
            RnaRef::Children(_, key) => ("coll", key.clone()),
            RnaRef::Selected => ("coll", "selected_objects".into()),
        };
        let owner = match &reference {
            RnaRef::Children(parent, _) => Some(type_name(run.engine.value(*parent)?.ty())),
            _ => None,
        };
        let parent = match &reference {
            RnaRef::Children(h, key) if matches!(key.as_str(), "freestyle_settings.linesets" | "materials" | "modifiers"
                | "tracks" | "plane_tracks" | "markers" | "reconstruction.cameras") || key.starts_with("tracking.")
                || key == "points" && owner.as_deref() == Some("CurveProfile")
                || key == "layers" && owner.as_deref() == Some("Mask")
                || key == "splines" && owner.as_deref() == Some("MaskLayer")
                || key == "path" && owner.as_deref() == Some("SpaceNodeEditor") =>
                Some(("parent", HostValue::Number(run.refs.intern(RnaRef::Record(*h))))),
            _ => None,
        };
        // The record a collection belongs to, so interface code can name it as `owner.key`.
        let holder = match &reference {
            RnaRef::Children(h, _) => {
                Some(("p", HostValue::Number(run.refs.intern(RnaRef::Record(*h)))))
            }
            _ => None,
        };
        let ty = typed_name(run, &reference);
        let label = if let RnaRef::Record(h) = &reference {
            let sdna = run.engine.value(*h)?.ty();
            let label = if ty == "Modifier" { sdna.strip_suffix("Data").unwrap_or(sdna) } else { &ty };
            run.refs.record_names.insert(*h, label.to_owned().into());
            Some(("label", HostValue::from(label)))
        } else {
            None
        };
        Ok(HostValue::object(
            [
                ("k", HostValue::from(kind)),
                ("t", HostValue::from(ty)),
                ("of", HostValue::from(of)),
            ]
            .into_iter()
            .chain(owner.map(|owner| ("owner", HostValue::from(owner))))
            .chain(parent)
            .chain(holder)
            .chain(label),
        ))
    })
}

fn outliner_row_value(run: &mut Run<'_>,tree: &ba_core::dom::outliner_tree::OutlinerTree,index: usize,visible: bool) -> HostValue {
    let row=&tree.rows[index];
    let strip_type=|run: &Run<'_>,row: &ba_core::dom::outliner_tree::OutlinerRow|
        (row.kind()==26).then(||row.target.and_then(|id|run.engine.value(id).ok()).map(|strip|strip.int("type"))).flatten()
            .map_or(HostValue::Null,|kind|HostValue::Number(kind as f64));
    let strip=strip_type(run,row);
    let children=if row.closed() {
        let icons=tree.closed_icons(run.engine,index);
        HostValue::array(icons.into_iter().map(|(child,count)|HostValue::object([
            ("kind",HostValue::Number(f64::from(child.kind()))),
            ("strip_type",strip_type(run,child)),
            ("target",child.target.map_or(HostValue::Null,|id|wrap_record(run,id))),
            ("label",HostValue::from(child.label.as_str())),
            ("count",HostValue::Number(count as f64)),
        ])))
    }else{HostValue::Null};
    let mut handle=|value: Option<Handle>| value.map_or(HostValue::Null,|id|wrap_record(run,id));
    HostValue::object([
        ("closed_children",children),
        ("index",HostValue::Number(index as f64)),
        ("parent",row.parent().map_or(HostValue::Null,|p|HostValue::Number(p as f64))),
        ("depth",HostValue::Number(row.depth() as f64)),
        ("kind",HostValue::Number(f64::from(row.kind()))),
        ("strip_type",strip),
        ("label",HostValue::from(row.label.as_str())),
        ("target",handle(row.target)),
        ("collection",handle(row.collection)),
        ("layer",handle(row.layer_collection)),
        ("owner",handle(row.owner)),
        ("property",row.rna.as_ref().map_or(HostValue::Null,|p|HostValue::from(p.path.as_str()))),
        ("value_field",row.value_field.as_ref().map_or(HostValue::Null,|field|HostValue::object([
            ("identifier",HostValue::from(field.identifier.as_str())),
            ("element",field.element.map_or(HostValue::Null,|index|HostValue::Number(index as f64))),
            ("pointer",HostValue::Bool(field.pointer)),
        ]))),
        ("visible",HostValue::Bool(visible)),
        ("closed",HostValue::Bool(row.closed())),
        ("has_children",HostValue::Bool(row.lazy_children||tree.rows.get(index+1).is_some_and(|next|next.parent()==Some(index)))),
        ("selected",HostValue::Bool(row.selected())),
        ("active",HostValue::Bool(row.active())),
        ("renaming",HostValue::Bool(row.renaming())),
    ])
}

pub(super) fn ui_region_categories(args: Vec<HostValue>) -> Host {
    step("uicategories", |run| {
        let RnaRef::Record(region) = run.refs.get(number(&args, 0)?)? else {
            return Err(ShimError::rna_type("expected a Region"));
        };
        let history = HostValue::array(run.engine.screen_panel_category_history(region)?.map(HostValue::from));
        match args.get(1) {
            Some(HostValue::Array(values)) => {
                let categories = values.iter().map(|value| match value {
                    Some(HostValue::String(name)) => Ok(name.to_string()),
                    _ => Err(ShimError::rna_type("expected a panel category string")),
                }).collect::<Rna<Vec<_>>>()?;
                run.engine.screen_set_panel_categories(region, categories);
            }
            None | Some(HostValue::Undefined) => {}
            _ => return Err(ShimError::rna_type("expected a list of panel categories")),
        }
        Ok(history)
    })
}

/// A property: a value, a pointer (`{__r, c}`), null, or undefined when the type has none.
fn get(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let key = text_ref(&args, 1)?;
        if matches!(key.as_ref(), "name" | "matrix_world")
            && let RnaRef::Record(handle) = reference
        {
            let value = run.engine.value(handle).map_err(|e| at(run, &reference, &key, e))?;
            if value.ty() == "Object" {
                if key == "name" {
                    return Ok(HostValue::from(value.id_name()));
                }
                if let Some(columns) = run.engine.transform_original_matrix(handle) {
                    return Ok(HostValue::array(columns.map(float_value)));
                }
                if value.ptr("adt") == 0 {
                    let columns = run.engine.object_world_matrix(handle)
                        .map_err(|e| at(run, &reference, &key, e))?;
                    return Ok(HostValue::array(columns.map(float_value)));
                }
            }
        }
        if key.ends_with("_grid") && let RnaRef::Record(handle) = &reference
            && let Some(values) = run.engine.fluid_rna_grid(*handle,&key).map_err(|e|at(run,&reference,&key,e))?
        {
            return Ok(HostValue::TypedArray(psychoscript::TypedArray::from_f32(&values)));
        }
        if key == "sample_overlay" && let RnaRef::Record(space)=&reference
            && run.engine.value(*space)?.ty()=="SpaceImage"
        {
            return Ok(run.engine.image_editor_sample_overlay(*space).map_or(HostValue::Null,|s|{
                HostValue::from_json(&json!({"pixel":s.pixel,"tile":s.tile,"region_position":s.region_position,
                    "size":s.sample_size,"rgba":s.rgba,"linear_rgb":s.linear_rgb}))
            }));
        }
        if key == "outliner_rows" && let RnaRef::Record(handle) = &reference
            && matches!(run.engine.value(*handle)?.ty(), "SpaceOutliner" | "SpaceOops")
        {
            let scene = run.engine.active_scene()?;
            let tree = run.engine.outliner_tree(*handle, scene, apidata::outliner_properties)?;
            let mut visible = tree.visible().into_iter().peekable();
            return Ok(HostValue::array((0..tree.rows.len()).map(|index| {
                let is_visible = visible.peek() == Some(&index);
                if is_visible { visible.next(); }
                outliner_row_value(run,&tree,index,is_visible)
            })));
        }
        if key == "bakes" && let RnaRef::Record(handle) = &reference
            && run.engine.value(*handle)?.ty() == "NodesModifierData"
        {
            run.engine.simzone_prepare_modifier(*handle)?;
            return Ok(HostValue::from_json(&run.engine.get_json(*handle,&key)?));
        }
        if matches!(reference, RnaRef::Data) && key == "is_dirty" {
            return Ok(HostValue::Bool(run.is_dirty()));
        }
        if matches!(reference, RnaRef::Data) {
            if key == "remote_asset_listing" {
                return Ok(HostValue::from_json(&super::ops::remote_asset_listing(run)?));
            }
            if key == "remote_asset_jobs" && !run.policy.confined() {
                return Ok(HostValue::from_json(&run.engine.asset_jobs_json()));
            }
        }
        if matches!(&key[..], "is_animation_playing" | "show_fullscreen" | "show_statusbar")
            && let RnaRef::Record(handle) = &reference
            && let screen = run.engine.value(*handle)?
            && screen.ty() == "bScreen"
        {
            let visible = match &key[..] {
                "is_animation_playing" => run.engine.screen_playback(*handle).is_some(),
                "show_fullscreen" => matches!(screen.int("state"), 1 | 2),
                _ => screen.int("flag") & 2 == 0,
            };
            return Ok(HostValue::Bool(visible));
        }
        if key=="search_filter"
            && let RnaRef::Record(handle)=&reference
            && run.engine.value(*handle)?.ty()=="ARegion"
        {
            return Ok(HostValue::from(run.engine.screen_region_search(*handle)));
        }
        if matches!(&key[..], "_studio_screen_state" | "_studio_region_layout" | "_studio_playback" | "_studio_view_states")
            && let RnaRef::Record(handle) = &reference
        {
            let record = run.engine.value(*handle)?;
            match (record.ty(), &key[..]) {
                ("bScreen", "_studio_screen_state") => return Ok(HostValue::Number(record.int("state") as f64)),
                ("bScreen", "_studio_playback") => {
                    return Ok(HostValue::from_json(&run.engine.screen_playback(*handle).map_or(Value::Null, |timer| {
                        json!({"reverse":timer.reverse,"sync":timer.sync})
                    })));
                }
                ("ARegion", "_studio_view_states") => {
                    let states=record.list("view_states").filter_map(|view| {
                        let name=view.string("idname");
                        let handle=run.engine.screen_view_state(*handle,name).ok()??;
                        let items=run.engine.screen_view_items(handle);
                        Some(json!({"id":name,"record":handle.token(),"filter_visible":view.int("state.flag")&1!=0,
                            "search":view.string("state.search_string"),"scroll":view.int("state.scroll_offset"),
                            "active":items.and_then(|s|s.active.as_deref()),"selected":items.map(|s|&s.selected),
                            "renaming":items.and_then(|s|s.renaming.as_deref()),"collapsed":items.map(|s|&s.collapsed)}))
                    }).collect::<Vec<_>>();
                    return Ok(HostValue::from_json(&json!(states)));
                }
                ("ARegion", "_studio_region_layout") => {
                    return Ok(HostValue::from_json(&json!({
                        "alignment": record.int("alignment") & 15,
                        "sizex": record.int("sizex"),
                        "hidden": record.int("flag") & 1 != 0,
                        "filter_visible": record.int("flag") & (1<<13) != 0,
                        "filter_focus": run.engine.screen_focused_widget(*handle).map(|(target,field)|
                            json!({"record":target.token(),"property":field})),
                        "bounds": [record.int("winrct.xmin"),record.int("winrct.ymin"),
                                   record.int("winrct.xmax"),record.int("winrct.ymax")]
                    })));
                }
                _ => {}
            }
        }
        if let Some(value) = apidata::get(run, &reference, &key)
            .map_err(|error| at(run, &reference, &key, error))?
        {
            return Ok(value);
        }
        if matches!(reference, RnaRef::Context) && key == "mode" {
            return Ok(HostValue::from(context_mode(run)));
        }
        if matches!(key.as_ref(), "mode" | "pose")
            && let RnaRef::Record(handle) = &reference
            && run.engine.kind(*handle).ok() == Some(Kind::Object)
        {
            if key == "mode" {
                return Ok(HostValue::from(run.object_mode(*handle)));
            }
            if key == "pose" {
                let obj = run.engine.value(*handle)?;
                if obj.int("type") != 25 {
                    return Ok(HostValue::Null);
                }
                let linked = obj.ptr("id.lib") != 0;
                let pose = if linked {
                    run.engine.ptr(*handle, "pose")?
                } else {
                    run.engine.ensure_object_pose(*handle)?
                };
                return Ok(match pose {
                    Some(p) => wrap(run, RnaRef::Record(p)),
                    None => HostValue::Null,
                });
            }
        }
        // The library a linked data-block comes from; null for a local one.
        if key == "library"
            && let RnaRef::Record(handle) = &reference
        {
            // A record a data-block owns comes from where its data-block does.
            let value = run.engine.value(*handle)?;
            let owner = if value.field("id.name").is_some() {
                Some(value)
            } else {
                value.get(handle.owner())
            };
            if let Some(owner) = owner.filter(|owner| owner.field("id.name").is_some()) {
                let address = owner.ptr("id.lib");
                let library = run
                    .engine
                    .items(Kind::Library)
                    .into_iter()
                    .find(|library| address != 0 && library.old() == address);
                return Ok(match library {
                    Some(library) => wrap(run, RnaRef::Record(library)),
                    None => HostValue::Null,
                });
            }
        }
        // AnimData.action_slot -> the slot bound on `action` (or `action.slots[0]`).
        if key == "action_slot"
            && let RnaRef::Record(handle) = &reference
            && run.engine.value(*handle)?.ty() == "AnimData"
        {
            let adt = run.engine.value(*handle)?;
            let slot_handle_num = if adt.field("action_slot_handle").is_some() {
                adt.int("action_slot_handle")
            } else {
                0
            };
            let found = run.engine.ptr(*handle, "action")?.and_then(|act| {
                let slots = run.engine.collection_items(act, "slots").ok()?;
                if slot_handle_num != 0 {
                    slots
                        .iter()
                        .copied()
                        .find(|&s| {
                            run.engine
                                .value(s)
                                .is_ok_and(|v| v.int("handle") == slot_handle_num)
                        })
                        .or_else(|| slots.first().copied())
                } else {
                    slots.first().copied()
                }
            });
            return Ok(match found {
                Some(slot) => wrap(run, RnaRef::Record(slot)),
                None => HostValue::Null,
            });
        }
        // A node link's ends, which its record keeps under other names.
        if let RnaRef::Record(handle) = &reference
            && let Some(field) = match key.as_ref() {
                "from_node" => Some("fromnode"),
                "to_node" => Some("tonode"),
                "from_socket" => Some("fromsock"),
                "to_socket" => Some("tosock"),
                _ => None,
            }
            && run.engine.value(*handle)?.ty() == "bNodeLink"
        {
            return Ok(match run.engine.ptr(*handle, field)? {
                Some(end) => wrap(run, RnaRef::Record(end)),
                None => HostValue::Null,
            });
        }
        match reference.get(run.engine, &key) {
            Ok(RnaValue::Ref(target)) => Ok(wrap(run, target)),
            Ok(RnaValue::Value(value)) => Ok(HostValue::from_json(&match &reference {
                RnaRef::Record(handle) => animated(run, *handle, &key, value),
                _ => value,
            })),
            Err(error) if error.code == BA_ERR_NOT_FOUND => Ok(match &reference {
                RnaRef::Record(handle) => {
                    if let Some(ty) = run.engine.generated_rna_subrecord(*handle, &key)? {
                        HostValue::from_json(&json!({"__rna_subrecord": ty}))
                    } else {
                        match described(run.engine, *handle, &key)? {
                            Some(value) => HostValue::from_json(&value),
                            None => HostValue::Undefined,
                        }
                    }
                }
                _ => HostValue::Undefined,
            }),
            Err(error) => Err(at(run, &reference, &key, error)),
        }
    })
}

/// Node animation belongs to the tree, including trees embedded in another ID.
fn may_be_animated(run: &Run<'_>, handle: Handle, reading: bool) -> bool {
    let Ok(value) = run.engine.value(handle) else {
        return false;
    };
    if matches!(value.ty(), "bNode" | "bNodeSocket") {
        // A write is held even if this script gives the tree animation later.
        if !reading {
            return true;
        }
        let Some(owner) = value.file().get(handle.owner()) else { return false; };
        let tree = if owner.ty() == "bNodeTree" { Some(owner) } else { owner.follow("nodetree") };
        // Do not build a socket's action path (which searches the tree) for an unanimated tree.
        return tree.is_some_and(|tree| tree.ptr("adt") != 0);
    }
    if value.ty() == "bNodeTree" {
        return !reading || value.ptr("adt") != 0;
    }
    let owner = if value.field("id.name").is_some() { Some(value) } else { value.get(handle.owner()) };
    owner.is_some_and(|owner| owner.ptr("adt") != 0)
}

/// A property as the scene's frame has it: where an F-curve or a driver animates an element,
/// its value at the current frame, as Blender's last evaluation left it in the data-block.
/// What the program wrote since the frame last changed is still what it wrote.
fn animated(run: &Run<'_>, handle: Handle, key: &str, authored: Value) -> Value {
    // A graph copy already stores what its evaluation wrote, except custom properties.
    if run.apidata_graphs.is_active() && !key.starts_with('[') {
        return authored;
    }
    // `enabled` is the inverse view of the flag that `mute` animates.
    if key == "enabled" && let Some(on) = authored.as_bool()
        && run.engine.value(handle).is_ok_and(|value| value.ty() == "bConstraint")
    {
        return json!(animated(run, handle, "mute", json!(!on)) != json!(true));
    }
    let scalar = |value: &Value| matches!(value, Value::Number(_) | Value::Bool(_));
    let len = match &authored {
        Value::Array(items) if !items.is_empty() && items.iter().all(scalar) => items.len(),
        value if scalar(value) => 1,
        _ => return authored,
    };
    if !may_be_animated(run, handle, true) || run.held.contains(&(handle, key.to_owned(), -1)) {
        return authored;
    }
    let Ok(Some(sampled)) = run.engine.animated_values_with_actions(handle, key, len, |action| {
        run.pending_actions.get(&action).map(|(previous, _)| previous.document())
    }) else {
        return authored;
    };
    // Match the animation system's RNA coercions before reporting sampled values.
    let coerce = |authored: &Value, value: f32| match authored {
        Value::Bool(_) => json!(value > 1.0 - f32::EPSILON),
        Value::Number(n) if n.is_f64() => json!(value),
        _ => json!(value as i64),
    };
    let element = |index: usize, authored: &Value| match sampled.get(index).copied().flatten() {
        Some(value) if !run.held.contains(&(handle, key.to_owned(), index as i32))
            && !run.engine.is_animated_write_held(handle, key, index as i32) => {
            coerce(authored, value)
        }
        _ => authored.clone(),
    };
    match &authored {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| element(index, item))
                .collect(),
        ),
        value => element(0, value),
    }
}

/// The program wrote the property: it reads back what it wrote until the frame changes.
fn hold(run: &mut Run<'_>, handle: Handle, key: &str, index: i32) {
    if !run.apidata_graphs.is_active() && may_be_animated(run, handle, false) {
        run.held.insert((handle, key.to_owned(), index));
        if index < 0 {
            run.clobbered
                .retain(|(h, k, _), _| !(*h == handle && k == key));
            run.held_values
                .retain(|(h, k, _), _| !(*h == handle && k == key));
        } else {
            run.clobbered.remove(&(handle, key.to_owned(), index));
        }
        if let Ok(val) = run.engine.get_json(handle, key) {
            if index >= 0
                && let Some(arr) = val.as_array()
                && let Some(elem) = arr.get(index as usize).and_then(Value::as_f64)
            {
                run.held_values
                    .insert((handle, key.to_owned(), index), elem);
            } else if let Some(s) = val.as_f64() {
                run.held_values.insert((handle, key.to_owned(), index), s);
            } else if index < 0 && let Some(arr) = val.as_array() {
                for (i, value) in arr.iter().enumerate() {
                    if let Some(value) = value.as_f64() {
                        run.held_values.insert((handle, key.to_owned(), i as i32), value);
                    }
                }
            }
        }
    }
}

/// Before keying, materialize the frame sample without reporting it as a script write.
fn settle(run: &mut Run<'_>, handle: Handle, path: &str) -> Rna<()> {
    if !may_be_animated(run, handle, true) {
        return Ok(());
    }
    let Ok(authored) = run.engine.get_json(handle, path) else {
        return Ok(());
    };
    let now = animated(run, handle, path, authored.clone());
    if now == authored {
        return Ok(());
    }
    run.engine.set_animated_sample_for_keyframe(handle, path, now)
}
/// What a record says of itself that the engine's property table does not carry: a modifier's
/// and a constraint's type, a node's type name, an F-curve's path, a library's file.
fn described(engine: &ba_core::dom::NativeEngine, handle: Handle, key: &str) -> Rna<Option<Value>> {
    Ok(match (engine.kind(handle)?, key) {
        (Kind::Modifier, "type") => Some(json!(engine.modifier_kind(handle)?)),
        (Kind::Constraint, "type") => Some(json!(engine.constraint_kind(handle)?)),
        (Kind::Node, "bl_idname") => Some(json!(engine.value(handle)?.string("idname"))),
        (Kind::Node, "type") => Some(json!(super::node_types::node_type_from_idname(
            engine.value(handle)?.string("idname")
        ))),
        // The object's active slot, which it counts from one.
        (Kind::Object, "active_material_index") => {
            Some(json!((engine.value(handle)?.int("actcol") - 1).max(0)))
        }
        (Kind::Socket, "identifier") => Some(json!(engine.value(handle)?.string("identifier"))),
        (Kind::Socket, "bl_idname") => Some(json!(engine.value(handle)?.string("idname"))),
        (Kind::Library, "filepath") => {
            let library = engine.value(handle)?;
            Some(json!(if library.field("filepath").is_some() {
                library.string("filepath")
            } else {
                library.string("name")
            }))
        }
        (Kind::FCurve, "data_path") => {
            let curve = engine.value(handle)?;
            // The path is a string the curve points at, or (older files) one it holds.
            Some(match curve.data("rna_path") {
                Some(bytes) => {
                    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
                    json!(String::from_utf8_lossy(&bytes[..end]))
                }
                None => json!(curve.string("rna_path")),
            })
        }
        _ => None,
    })
}

/// Whether the type has the property, so a write to it is a property write.
fn has(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        if matches!(reference, RnaRef::Data) && key == "is_dirty" {
            return Ok(HostValue::Bool(true));
        }
        if let RnaRef::Record(handle) = &reference
            && let Ok(record) = run.engine.value(*handle)
            && match (record.ty(), key.as_str()) {
                ("ScrArea", "type" | "ui_type") | ("bScreen", "show_statusbar") => true,
                ("bScreen", "_studio_history") => run.engine.screen_editor_attached(),
                _ => false,
            }
        {
            return Ok(HostValue::Bool(true));
        }
        if let RnaRef::Record(handle) = &reference
            && run.engine.kind(*handle).ok() == Some(Kind::FCurve)
            && key == "data_path"
        {
            return Ok(HostValue::Bool(true));
        }
        if let RnaRef::Record(handle) = &reference
            && run.engine.kind(*handle).ok() == Some(Kind::Scene)
            && (key
                .strip_prefix("cycles.")
                .is_some_and(ba_core::dom::NativeEngine::is_scene_cycles_property)
                || matches!(
                    key.as_str(),
                    "cycles_curves.shape" | "cycles_curves.subdivisions"
                ))
        {
            return Ok(HostValue::Bool(true));
        }
        if let RnaRef::Record(handle) = &reference
            && run.engine.kind(*handle).ok() == Some(Kind::Material)
            && key
                .strip_prefix("cycles.")
                .is_some_and(ba_core::dom::NativeEngine::is_material_cycles_property)
        {
            return Ok(HostValue::Bool(true));
        }
        match reference.get(run.engine, &key) {
            Ok(_) => Ok(HostValue::Bool(true)),
            Err(error) if error.code == BA_ERR_NOT_FOUND => Ok(HostValue::Bool(false)),
            Err(error) => Err(at(run, &reference, &key, error)),
        }
    })
}

fn set(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        if key == "_studio_history" && run.engine.screen_editor_attached()
            && let RnaRef::Record(handle) = &reference
            && run.engine.value(*handle)?.ty() == "bScreen"
        {
            match args.get(2) {
                Some(HostValue::Bool(false)) => run.engine.editor_undo_ensure_baseline()?,
                Some(HostValue::Bool(true)) => run.engine.editor_undo_push()?,
                _ => return Err(ShimError::value("_studio_history expects a boolean")),
            }
            return Ok(HostValue::Undefined);
        }
        if key=="search_filter"
            && let RnaRef::Record(handle)=&reference
            && run.engine.value(*handle)?.ty()=="ARegion"
        {
            let Some(HostValue::String(value))=args.get(2) else {
                return Err(ShimError::value("search_filter expects a string"));
            };
            run.engine.screen_set_region_search(*handle,value.to_string_lossy().into_owned());
            return Ok(HostValue::Undefined);
        }
        if key == "show_statusbar"
            && let RnaRef::Record(handle) = &reference
            && let screen = run.engine.value(*handle)?
            && screen.ty() == "bScreen"
        {
            use ba_core::dom::screen_fields::ScreenField;
            let Some(HostValue::Bool(visible)) = args.get(2) else {
                return Err(ShimError::value("show_statusbar expects a boolean"));
            };
            let flag = screen.int("flag");
            let next = if *visible { flag & !2 } else { flag | 2 };
            if next != flag {
                run.engine.screen_fields(&[(*handle, &[ScreenField::Int("flag", next)])])?;
                run.touched = true;
            }
            return Ok(HostValue::Undefined);
        }
        if key == "data_path"
            && let RnaRef::Record(handle) = &reference
            && run.engine.kind(*handle).ok() == Some(Kind::FCurve)
        {
            let path = match args.get(2) {
                Some(HostValue::String(s)) => s.to_string_lossy().into_owned(),
                _ => {
                    return Err(at(
                        run,
                        &reference,
                        &key,
                        ShimError::value("data_path expects a string"),
                    ));
                }
            };
            run.engine
                .set_fcurve_data_path(*handle, &path)
                .map_err(|error| at(run, &reference, &key, error))?;
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        let value = match args.get(2) {
            Some(value) if value.get("__r").is_some() => match reference_of(run, Some(value))? {
                Some(target) => RnaValue::Ref(target),
                None => RnaValue::Value(Value::Null),
            },
            Some(HostValue::Undefined) | None => {
                return Err(at(
                    run,
                    &reference,
                    &key,
                    ShimError::value("cannot assign undefined"),
                ));
            }
            Some(value) => {
                RnaValue::Value(to_json(value).map_err(|error| at(run, &reference, &key, error))?)
            }
        };
        if matches!(key.as_str(),"type"|"ui_type")
            && let RnaRef::Record(area)=&reference
            && run.engine.value(*area).is_ok_and(|v|v.ty()=="ScrArea")
        {
            let RnaValue::Value(Value::String(name))=value else {
                return Err(at(run,&reference,&key,ShimError::value("area editor type must be an enum identifier")));
            };
            let scene=run.engine.active_scene()?;
            let changed=run.engine.screen_set_space(*area,scene,&name,key=="ui_type",false)
                .map_err(|error|at(run,&reference,&key,error))?;
            run.touched|=changed;
            return Ok(HostValue::Undefined);
        }
        if key == "name"
            && run.apidata_graphs.is_active()
            && let RnaRef::Record(handle) = &reference
            && run.engine.value(*handle)?.ty() == "ViewLayer"
        {
            let RnaValue::Value(Value::String(name)) = value else {
                return Err(at(run, &reference, &key, ShimError::value("expected a string")));
            };
            run.engine.tracking_view_layer_rename(*handle, &name)
                .map_err(|error| at(run, &reference, &key, error))?;
            return Ok(HostValue::Undefined);
        }
        reference
            .set(run.engine, &key, value)
            .map_err(|error| at(run, &reference, &key, error))?;
        run.touched = true;
        run.wrote = true;
        if let RnaRef::Record(handle) = &reference {
            hold(run, *handle, &key, -1);
        }
        Ok(HostValue::Undefined)
    })
}

fn len(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        Ok(HostValue::Number(reference.len(run.engine)? as f64))
    })
}

/// The item at an index (negative from the end), or -1.
fn item_at(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let index = number(&args, 1)?;
        let items = reference.items(run.engine)?;
        let index = if index < 0. {
            index + items.len() as f64
        } else {
            index
        };
        if index < 0. || index.fract() != 0. || index >= items.len() as f64 {
            return Ok(HostValue::Number(-1.));
        }
        Ok(wrap_record(run, items[index as usize]))
    })
}

fn named_handle(run: &Run<'_>, reference: &RnaRef, name: &str) -> Rna<Option<Handle>> {
    if let RnaRef::Children(owner, key) = reference {
        match (run.engine.value(*owner)?.ty(), key.as_str()) {
            ("Object", "modifiers") => return modifiers::item_named(run, *owner, name),
            ("FCurve" | "NlaStrip", "modifiers") => return animation::item_named(run, *owner, key, name),
            ("LayerCollection", "children") => return render::item_named(run, *owner, key, name),
            _ => (),
        }
    }
    reference.named(run.engine, name)
}

/// The item of a name, or -1.
fn item_named<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let reference = run.refs.get_ref(vm_number(&args, 0)?)?;
        let name = cx.text(args.get(1)).ok_or_else(|| ShimError::value("expected a name"))?;
        let Some(handle) = named_handle(run, reference, &name)? else { return Ok(Val::num(-1.)) };
        let document = run.engine.document();
        let typed = |label| document.id_block_meta(handle.old()).is_some_and(|block| {
            document.dna().structure(block.sdna).is_some_and(|record| record.name == label && block.len >= record.size)
        });
        let (label, tag) = match reference {
            RnaRef::Ids(Kind::Object) if typed("Object") => ("Object", REF_TAG),
            RnaRef::Ids(Kind::Mesh) if typed("Mesh") => ("Mesh", 2. * REF_TAG),
            _ => ("", 0.),
        };
        let id = run.refs.intern_known(RnaRef::Record(handle), label);
        Ok(Val::num(id + tag))
    })
}

fn python_item_named(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get_ref(number(&args, 0)?)?;
        let name = text_ref(&args, 1)?;
        let found = named_handle(run, reference, &name)?;
        Ok(found.map_or(HostValue::Number(-1.), |handle| wrap_record(run, handle)))
    })
}

const REF_TAG: f64 = 4_294_967_296.0; // 2^32, above the u32 handle space.

fn items<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let reference = run.refs.get(vm_number(&args, 0)?)?;
        let typed = args.get(1).as_bool() == Some(true);
        let refs = &mut run.refs;
        let encode = |refs: &mut Refs, handle, object| {
            let id = refs.intern_known(RnaRef::Record(handle), if object { "Object" } else { "" });
            if object { id + REF_TAG } else { id }
        };
        let values = if typed && reference == RnaRef::Ids(Kind::Object) {
            let count = run.engine.document().id_count(Kind::Object.code());
            refs.reserve_records(count);
            refs.prepare_object_columns(run.engine);
            let items = RnaRef::map_ids(run.engine, Kind::Object, |handle, value| {
                let object = value.ty() == "Object";
                let encoded = encode(refs, handle, object);
                if object {
                    let layout = refs.object_layout(value);
                    let location = layout.location.filter(|_| layout.animation.is_some_and(|pos| value.ptr_at(pos) == 0))
                        .map_or([f32::NAN; 3], |loc| std::array::from_fn(|i| f32::from_bits(value.u32_at(loc + 4 * i))));
                    let ty = layout.object_type.map(|pos| value.uint_at(pos, 2) as i16);
                    refs.set_object_columns(encoded - REF_TAG, location, ty);
                }
                encoded
            });
            cx.number_array(items)
        } else if let RnaRef::Ids(kind) = reference {
            refs.reserve_records(run.engine.document().id_count(kind.code()));
            let items = RnaRef::map_ids(run.engine, kind, |handle, _| encode(refs, handle, false));
            cx.number_array(items)
        } else {
            let object_list = typed && matches!(&reference, RnaRef::Children(_, name) if matches!(name.as_str(), "objects" | "all_objects"));
            let document = run.engine.document();
            let items = reference.items(run.engine)?;
            refs.reserve_records(items.len());
            cx.number_array(items.into_iter().map(|handle| {
                // Collection traversal already checked the handle's lifetime.
                let object = object_list && handle.old() == handle.owner()
                    && document.id_block_meta(handle.old()).is_some_and(|block| {
                        document.dna().structure(block.sdna)
                            .is_some_and(|record| record.name == "Object" && block.len >= record.size)
                    });
                encode(refs, handle, object)
            }))
        };
        Ok(values)
    })
}

fn id_keys<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let reference = run.refs.get_ref(vm_number(&args, 0)?)?;
        let RnaRef::Ids(kind) = *reference else { return Ok(Val::undefined()); };
        let names: Vec<_> = RnaRef::map_ids(run.engine, kind, |_, value| cx.string(value.id_name())).collect();
        Ok(cx.array(&names))
    })
}

/// Find both socket owners in one walk, without building each node's socket arrays.
fn socket_nodes(run: &Run<'_>, tree: Handle, sockets: [Handle; 2]) -> Rna<[(Handle, bool); 2]> {
    let missing = || ShimError::value("the socket is not in this node tree");
    if sockets.iter().any(|&socket| socket.owner() != tree.owner() || run.engine.value(socket).is_err()) {
        return Err(missing());
    }
    let mut found = [None; 2];
    for node in run.engine.nodes(tree)? {
        let value = run.engine.value(node)?;
        for (field, output) in [("outputs", true), ("inputs", false)] {
            for socket in value.list(field) {
                for (result, requested) in found.iter_mut().zip(sockets) {
                    if result.is_none() && socket.old() == requested.old() {
                        *result = Some((node, output));
                    }
                }
            }
        }
        if let [Some(a), Some(b)] = found {
            return Ok([a, b]);
        }
    }
    Err(missing())
}

/// `collection.new(...)`: a data-block, or a record under its owner.
fn create(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        run.touched = true;
        if let RnaRef::Children(owner, key) = &reference {
            if let Some(handle) = freestyle::create(run, *owner, key, &args)? {
                return Ok(wrap_record(run, handle));
            }
            let handled = match (run.engine.value(*owner)?.ty(), key.as_str()) {
                ("Object", "modifiers") => modifiers::create(run, owner, key, &args)?,
                ("Curve", "splines") => Some(run.engine.legacy_spline_new(*owner, &text(&args, 1)?)?),
                ("MetaBall", "elements") => Some(apidata::create_meta_element(run, *owner, &args)?),
                ("Camera", "background_images") => Some(run.engine.api_camera_background_new(*owner)?),
                ("AssetMetaData", "tags") => Some(run.engine.asset_tag_new(
                    *owner, &text(&args, 1)?, matches!(args.get(2), Some(HostValue::Bool(true)))
                )?),
                ("Scene" | "ViewLayer", _) => render::create(run, owner, key, &args)?,
                ("Sequence" | "Strip", "modifiers") => vse::create(run, *owner, key, &args)?,
                ("Mask", "layers") => {
                    let name = optional_text(&args, 1).or_else(|| args.get(1).and_then(|o| o.get("name"))
                        .and_then(HostValue::as_str).map(str::to_owned));
                    Some(run.engine.vse_mask_child(*owner, name.as_deref().unwrap_or(""))?)
                }
                ("MaskLayer", "splines") => Some(run.engine.vse_mask_child(*owner, "")?),
                ("Object" | "bPoseChannel" | "bConstraint" | "bArmature" | "BoneCollection" | "FCurve" | "AnimData"
                | "NlaTrack" | "NlaStrip" | "bAction" | "ActionLayer" | "ActionStrip"
                | "ActionChannelBag", _) => animation::create(run, owner, key, &args)?,
                _ => None,
            };
            if let Some(handle) = handled {
                return Ok(wrap_record(run, handle));
            }
        }
        let made = match &reference {
            RnaRef::Ids(kind) if apidata::creates(*kind) => apidata::create(run, *kind, &args)?,
            RnaRef::Ids(Kind::Object) => {
                // The object's data or null, said: an argument that is not there is not null.
                if matches!(args.get(2), None | Some(HostValue::Undefined)) {
                    return Err(ShimError::value(
                        "D.objects.new(name, object_data): object_data is a data-block or null",
                    ));
                }
                let data = match reference_of(run, args.get(2))? {
                    Some(RnaRef::Record(handle)) => Some(handle),
                    Some(_) => return Err(ShimError::value("expected object data or null")),
                    None => None,
                };
                // bpy's objects.new makes an object in no collection: the program links it
                // where it belongs.
                let name = text(&args, 1)?;
                run.engine.create_unlinked_object(&name, data)?
            }
            RnaRef::Ids(Kind::Text) => run.engine.create_text(&text(&args, 1)?, "")?,
            RnaRef::Ids(Kind::Curve) => run.engine.legacy_curve_new(&text(&args, 1)?, &text(&args, 2)?)?,
            RnaRef::Ids(Kind::Mask) => run.engine.vse_mask_new(&text(&args, 1)?)?,
            RnaRef::Ids(Kind::LineStyle) => run.engine.create(Kind::LineStyle, &text(&args, 1)?)?,
            RnaRef::Ids(Kind::Texture) => particles::create_texture(run, &args)?,
            RnaRef::Ids(Kind::Library) => {
                return Err(ShimError::rna_type("bpy_prop_collection: attribute \"new\" not found"));
            }
            RnaRef::Ids(Kind::Light) => {
                // A light of a type that is none leaves no light behind.
                let name = text(&args, 1)?;
                let Some(kind) = optional_text(&args, 2) else {
                    return Err(ShimError::value(
                        "D.lights.new(name, type): type is POINT, SUN, SPOT or AREA",
                    ));
                };
                run.engine.transaction(|engine| {
                    let light = engine.create(Kind::Light, &name)?;
                    engine.set_json(light, "type", json!(kind))?;
                    Ok(light)
                })?
            }
            RnaRef::Ids(Kind::ShaderNodeTree) => {
                if !matches!(
                    args.get(2),
                    None | Some(HostValue::Undefined | HostValue::String(_))
                ) {
                    return Err(ShimError::value(
                        "D.node_groups.new(name, type): type is the name of a node tree type",
                    ));
                }
                let tree_idname = match optional_text(&args, 2).as_deref() {
                    None | Some("ShaderNodeTree") => "ShaderNodeTree",
                    Some("GeometryNodeTree") => "GeometryNodeTree",
                    Some("CompositorNodeTree") => "CompositorNodeTree",
                    Some("TextureNodeTree") => "TextureNodeTree",
                    Some(other) => {
                        return Err(ShimError::rna_type(format!(
                            "'{other}' is not a node tree type"
                        )));
                    }
                };
                run.engine
                    .create_node_group(&text(&args, 1)?, tree_idname)?
            }
            RnaRef::Ids(Kind::Material) => {
                let name = text(&args, 1)?;
                let dna = run.engine.document().dna();
                // Core creates and enables the default shader tree in the same
                // edit. Older layouts still take the checked compatibility path.
                if dna.find("bNodeTree").is_some()
                    && dna.find("Material").is_some_and(|id| dna.field(id, "use_nodes").is_some())
                {
                    run.engine.create(Kind::Material, &name)?
                } else {
                    run.engine.transaction(|engine| {
                        let mat = engine.create(Kind::Material, &name)?;
                        engine.enable_nodes(mat)?;
                        Ok(mat)
                    })?
                }
            }
            RnaRef::Ids(Kind::World) => {
                let name = text(&args, 1)?;
                run.engine.transaction(|engine| {
                    let world = engine.create(Kind::World, &name)?;
                    engine.enable_world_nodes(world)?;
                    Ok(world)
                })?
            }
            RnaRef::Ids(Kind::Image) => {
                let name = text(&args, 1)?;
                let count = args.iter().rposition(|arg| !matches!(arg, HostValue::Undefined)).unwrap_or(0);
                if count > 8 {
                    return Err(ShimError::rna_type(format!("BlendDataImages.new(): takes at most 8 arguments, got {count}")));
                }
                if count > 4 {
                    return Err(ShimError::rna_type("BlendDataImages.new(): required parameter \"alpha\" to be a keyword argument!"));
                }
                let mut alpha = false;
                let mut float_buffer = false;
                let mut color = [0.0_f32, 0.0, 0.0, 1.0];
                let mut is_data = false;
                let mut stereo3d = false;
                let mut tiled = false;
                match args.get(4) {
                    None | Some(HostValue::Undefined | HostValue::Null) => {}
                    Some(HostValue::Object(opts)) => {
                        for (k, v) in opts {
                            if matches!(v, HostValue::Undefined) {
                                continue;
                            }
                            match k.to_string_lossy().as_ref() {
                                "alpha" => match v {
                                    HostValue::Bool(b) => alpha = *b,
                                    _ => return Err(ShimError::value("alpha expects a boolean")),
                                },
                                "float_buffer" => match v {
                                    HostValue::Bool(b) => float_buffer = *b,
                                    _ => {
                                        return Err(ShimError::value(
                                            "float_buffer expects a boolean",
                                        ));
                                    }
                                },
                                "is_data" => match v {
                                    HostValue::Bool(b) => is_data = *b,
                                    _ => return Err(ShimError::value("is_data expects a boolean")),
                                },
                                "stereo3d" => match v {
                                    HostValue::Bool(value) => stereo3d = *value,
                                    _ => return Err(ShimError::rna_type("stereo3d expects a boolean")),
                                },
                                "tiled" => match v {
                                    HostValue::Bool(value) => tiled = *value,
                                    _ => return Err(ShimError::value("tiled expects a boolean")),
                                },
                                "color" => {
                                    let parsed = to_json(v)?;
                                    let arr = parsed
                                        .as_array()
                                        .filter(|a| a.len() == 3 || a.len() == 4)
                                        .ok_or_else(|| {
                                            ShimError::value("color expects 3 or 4 numbers")
                                        })?;
                                    for (i, item) in arr.iter().enumerate() {
                                        let f = item.as_f64().filter(|n| n.is_finite()).ok_or_else(
                                            || ShimError::value("color expects finite numbers"),
                                        )? as f32;
                                        color[i] = f;
                                    }
                                    if arr.len() == 3 {
                                        color[3] = 1.0;
                                    }
                                }
                                other => {
                                    return Err(ShimError::invalid(format!(
                                        "D.images.new: unknown option '{other}'"
                                    )));
                                }
                            }
                        }
                    }
                    Some(_) => {
                        return Err(ShimError::rna_type("BlendDataImages.new(): required parameter \"alpha\" to be a keyword argument!"));
                    }
                }
                if !alpha && args.get(4).and_then(|o| o.get("color")).is_none() {
                    color[3] = 1.0;
                }
                let side = |index: usize, what: &str| -> Rna<u32> {
                    match args.get(index) {
                        Some(HostValue::Number(n)) if n.is_finite() && n.fract() == 0. => {
                            if (1. ..=f64::from(u32::MAX)).contains(n) {
                                Ok(*n as u32)
                            } else {
                                Err(ShimError::range(format!(
                                    "{what} is not a size an image has"
                                )))
                            }
                        }
                        _ => Err(ShimError::value(format!("{what} expects a whole number"))),
                    }
                };
                let (width, height) = (side(2, "width")?, side(3, "height")?);
                run.engine.transaction(|engine| {
                    let image = engine.create(Kind::Image, &name)?;
                    engine.set_image_generated_meta(
                        image,
                        width,
                        height,
                        color,
                        float_buffer,
                        alpha,
                    )?;
                    if is_data {
                        engine.set_json(image, "colorspace_settings.name", json!("Non-Color"))?;
                    }
                    if tiled { engine.apidata_image_make_tiled(image)?; }
                    if stereo3d {
                        engine.image_editor_set_views(image, &[("left".into(), String::new()), ("right".into(), String::new())], false)?;
                    }
                    Ok(image)
                })?
            }
            RnaRef::Ids(Kind::Camera) => {
                let name = text(&args, 1)?;
                run.engine.transaction(|engine| {
                    let camera = engine.create(Kind::Camera, &name)?;
                    engine.set_json(camera, "dof.use_dof", json!(false))?;
                    engine.set_json(camera, "dof.focus_distance", json!(10.0))?;
                    engine.set_json(camera, "dof.aperture_fstop", json!(2.8))?;
                    engine.set_json(camera, "dof.aperture_blades", json!(0))?;
                    engine.set_json(camera, "dof.aperture_rotation", json!(0.0))?;
                    engine.set_json(camera, "dof.aperture_ratio", json!(1.0))?;
                    Ok(camera)
                })?
            }
            RnaRef::Ids(kind) => run.engine.create(*kind, &text(&args, 1)?)?,
            RnaRef::Children(owner, key) => match key.as_str() {
                "nodes" => {
                    let tree = run.engine.value(*owner)?.string("idname");
                    let (idname, name) = match args.get(1) {
                        Some(options @ HostValue::Object(_)) => {
                            let idname = options.get("type").and_then(HostValue::as_str)
                                .ok_or_else(|| ShimError::value("Nodes.new(type): type must be a string"))?;
                            (idname.to_owned(), default_node_name(tree, idname))
                        }
                        _ => {
                            let idname = text(&args, 1)?;
                            let name = optional_text(&args, 2)
                                .unwrap_or_else(|| default_node_name(tree, &idname));
                            (idname, name)
                        }
                    };
                    // An unregistered type would be saved as an "undefined" node without sockets.
                    if matches!(tree, "ShaderNodeTree" | "CompositorNodeTree" | "GeometryNodeTree" | "TextureNodeTree")
                        && ba_core::dom::NativeEngine::blender_editor_node(tree, &idname).is_none()
                    {
                        let hint = if idname == "CompositorNodeComposite" {
                            "; use NodeGroupOutput for the compositor's result"
                        } else {
                            ""
                        };
                        return Err(ShimError::rna_type(format!(
                            "node type {idname:?} is not registered for {tree}{hint}"
                        )));
                    }
                    run.engine.transaction(|engine| {
                        let node = engine.create_node(*owner, &idname, &name)?;
                        populate_default_node_sockets(engine, *owner, node, &idname)?;
                        Ok(node)
                    })?
                }
                "links" => {
                    let a = record_of(run, args.get(1))?;
                    let b = record_of(run, args.get(2))?;
                    let [(a_node, a_out), (b_node, b_out)] = socket_nodes(run, *owner, [a, b])?;
                    // bpy takes the two sockets in either order.
                    let (from, to) = match (a_out, b_out) {
                        (true, false) => ((a_node, a), (b_node, b)),
                        (false, true) => ((b_node, b), (a_node, a)),
                        _ => {
                            return Err(ShimError::value(
                                "a link joins one output socket to one input socket",
                            ));
                        }
                    };
                    let flag = |index, default| match args.get(index) {
                        Some(HostValue::Bool(value)) => Ok(*value),
                        None | Some(HostValue::Undefined) => Ok(default),
                        _ => Err(ShimError::value("expected a boolean node link option")),
                    };
                    run.engine.create_rna_link(*owner, from, to, flag(3, true)?, flag(4, false)?)?
                }
                other => {
                    if matches!(other, "timeline_markers" | "markers") {
                        let name = match args.get(1) {
                            Some(HostValue::String(s)) => s.to_string_lossy().into_owned(),
                            Some(HostValue::Object(o)) => o
                                .iter()
                                .find(|(k, _)| k.to_string_lossy() == "name")
                                .and_then(|(_, v)| match v {
                                    HostValue::String(s) => Some(s.to_string_lossy().into_owned()),
                                    _ => None,
                                })
                                .unwrap_or_else(|| "F_01".to_owned()),
                            _ => {
                                return Err(ShimError::value(
                                    "timeline_markers.new(name, {frame}): name expects a string",
                                ));
                            }
                        };
                        let mut frame = 1i32;
                        match args
                            .get(2)
                            .or_else(|| args.get(1).filter(|v| matches!(v, HostValue::Object(_))))
                        {
                            None | Some(HostValue::Undefined | HostValue::Null) => {}
                            Some(HostValue::Number(f)) if f.is_finite() && f.fract() == 0.0 => {
                                frame = *f as i32;
                            }
                            Some(HostValue::Object(o)) => {
                                for (k, v) in o {
                                    match k.to_string_lossy().as_ref() {
                                        "frame" => match v {
                                            HostValue::Number(f)
                                                if f.is_finite() && f.fract() == 0.0 =>
                                            {
                                                frame = *f as i32
                                            }
                                            HostValue::Undefined => {}
                                            _ => {
                                                return Err(ShimError::value(
                                                    "frame expects an integer",
                                                ));
                                            }
                                        },
                                        "name" => {}
                                        unk => {
                                            return Err(ShimError::invalid(format!(
                                                "timeline_markers.new: unknown option '{unk}'"
                                            )));
                                        }
                                    }
                                }
                            }
                            _ => {
                                return Err(ShimError::value(
                                    "timeline_markers.new: second argument must be frame or {frame}",
                                ));
                            }
                        }
                        run.engine.timeline_marker_new(*owner, &name, frame)?
                    } else if other == "vertex_groups" {
                        let name = match args.get(1) {
                            None | Some(HostValue::Undefined | HostValue::Null) => {
                                "Group".to_owned()
                            }
                            Some(HostValue::String(s)) => s.to_string_lossy().into_owned(),
                            Some(HostValue::Object(o)) => {
                                let mut n = "Group".to_owned();
                                for (k, v) in o {
                                    if k.to_string_lossy() == "name" {
                                        match v {
                                            HostValue::String(s) => {
                                                n = s.to_string_lossy().into_owned()
                                            }
                                            HostValue::Undefined => {}
                                            _ => {
                                                return Err(ShimError::value(
                                                    "vertex_groups.new: name expects a string",
                                                ));
                                            }
                                        }
                                    } else {
                                        return Err(ShimError::invalid(format!(
                                            "vertex_groups.new: unknown option '{}'",
                                            k.to_string_lossy()
                                        )));
                                    }
                                }
                                n
                            }
                            _ => {
                                return Err(ShimError::value(
                                    "vertex_groups.new: expected name or {name}",
                                ));
                            }
                        };
                        run.engine.vertex_group_new(*owner, &name)?
                    } else {
                        return Err(ShimError::unsupported(format!(
                            "{other}.new() is not available on this engine"
                        )));
                    }
                }
            },
            _ => return Err(ShimError::invalid("expected a collection")),
        };
        Ok(wrap_record(run, made))
    })
}

fn remove(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let item = record_of(run, args.get(1))?;
        run.touched = true;
        if let RnaRef::Children(owner, key) = &reference {
            if freestyle::remove(run, *owner, key, item)? {
                return Ok(HostValue::Undefined);
            }
            let handled = match (run.engine.value(*owner)?.ty(), key.as_str()) {
                ("Object", "modifiers") => modifiers::remove(run, *owner, key, item)?,
                ("Curve", "splines") => { run.engine.legacy_spline_remove(*owner, item)?; true }
                ("MetaBall", "elements") => { run.engine.apidata_remove_owned(*owner, item, "elems")?; true }
                ("AssetMetaData", "tags") => {
                    run.engine.asset_tag_remove(*owner, item)?;
                    true
                }
                ("IDOverrideLibrary", "properties") => {
                    run.engine.library_override_remove_property(*owner, item)?;
                    true
                }
                ("Scene" | "ViewLayer", _) => render::remove(run, *owner, key, item)?,
                ("Editing" | "Sequence" | "Strip", _) => vse::remove(run, *owner, key, item)?,
                ("Mask", "layers") | ("MaskLayer", "splines") => {
                    run.engine.vse_mask_remove(*owner, item)?;
                    true
                }
                ("Object" | "bPoseChannel" | "bConstraint" | "bArmature" | "BoneCollection" | "FCurve" | "AnimData"
                | "NlaTrack" | "NlaStrip" | "bAction" | "ActionLayer" | "ActionStrip"
                | "ActionChannelBag", _) => animation::remove(run, *owner, key, item)?,
                _ => false,
            };
            if handled {
                return Ok(HostValue::Undefined);
            }
        }
        match &reference {
            RnaRef::Ids(kind) => {
                if run.engine.kind(item)? != *kind {
                    return Err(ShimError::value(format!(
                        "expected a data-block of this collection ({kind:?})"
                    )));
                }
                // Match Blender 5.3 bpy.data.*.remove(id, do_unlink=True): default unlinks
                // references (e.g. bNode.id for Images, material slots, collections) while
                // honoring explicit `do_unlink: false`.
                let do_unlink = match args.get(2) {
                    Some(HostValue::Bool(b)) => *b,
                    _ => true,
                };
                if *kind == Kind::GreasePencil {
                    run.engine.gp_remove_data(item, do_unlink)?;
                } else if do_unlink {
                    run.engine.remove_unlinking(item)?;
                } else {
                    run.engine.remove(item)?;
                }
            }
            RnaRef::Children(owner, key) => match key.as_str() {
                "nodes" => run.engine.remove_node(*owner, item)?,
                "links" => run.engine.remove_link(*owner, item)?,
                "objects" | "children" => reference.unlink(run.engine, item)?,
                "timeline_markers" | "markers" => {
                    run.engine.timeline_marker_remove(*owner, item)?
                }
                "background_images" => run.engine.api_camera_background_remove(*owner, item)?,
                "vertex_groups" => {
                    let gname = run.engine.value(item)?.string("name").to_owned();
                    run.engine
                        .vertex_groups_remove(*owner, std::slice::from_ref(&gname), false)?;
                }
                other => {
                    return Err(ShimError::unsupported(format!(
                        "{other}.remove() is not available on this engine"
                    )));
                }
            },
            _ => return Err(ShimError::invalid("expected a collection")),
        }
        Ok(HostValue::Undefined)
    })
}

fn link(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let item = record_of(run, args.get(1))?;
        run.touched = true;
        // bpy raises when the object is already in the collection; the result is the same.
        let duplicate = matches!(&reference, RnaRef::Children(_, key) if key == "objects" || key == "children");
        if let Err(error) = reference.link(run.engine, item) {
            if duplicate
                && (error.message.contains("already linked")
                    || error.message.contains("already a child of parent"))
            {
                return Err(ShimError::new(ba_core::dom::BA_ERR_INVALID_ARG, "RNA_CALL", format!(
                    "'{}' is already in the collection",
                    run.engine.value(item)?.id_name()
                )));
            }
            return Err(error);
        }
        Ok(HostValue::Undefined)
    })
}

fn unlink(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let item = record_of(run, args.get(1))?;
        run.touched = true;
        reference.unlink(run.engine, item)?;
        Ok(HostValue::Undefined)
    })
}

enum ScalarProperty {
    CustomInt,
    PlainFloat { min: f64, max: f64 },
}

pub(super) struct BoundScalarProperty {
    reference: f64,
    handle: Handle,
    key: String,
    storage: ScalarProperty,
    value: f64,
    original: f64,
    writable: bool,
}

impl ScalarProperty {
    fn is_custom(&self) -> bool { matches!(self, Self::CustomInt) }

    fn encode(&self, input: f64) -> Option<f64> {
        match *self {
            Self::CustomInt if f64::from(input as i32) == input => Some(input),
            Self::PlainFloat { min, max } if (min..=max).contains(&input) => Some(f64::from(input as f32)),
            _ => None,
        }
    }
}

impl Run<'_> {
    pub(super) fn flush_scalar_property(&mut self) -> Rna<()> {
        if let Some(property) = self.scalar_property.take()
            && property.value.to_bits() != property.original.to_bits()
        {
            match property.storage {
                ScalarProperty::CustomInt => {
                    self.engine.idprop_set(property.handle, &property.key, json!(property.value as i32))?;
                }
                ScalarProperty::PlainFloat { min, max } => {
                    // The RNA hard bounds may not have exact float32 representations.
                    let input = property.value.clamp(min, max);
                    self.engine.set_json(property.handle, &property.key, json!(input))?;
                }
            }
            self.touched = true;
        }
        Ok(())
    }
}

fn int_property<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    scalar_property(cx, args, true)
}

fn plain_float_property<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    scalar_property(cx, args, false)
}

/// Existing unanimated scalars keep their storage and bypass per-access
/// property resolution. Conversions and computed properties remain on RNA.
fn scalar_property<'a>(cx: &mut HostCtx<'a>, args: Args<'a>, custom: bool) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let id = vm_number(&args, 0)?;
        let Some(key) = cx.text(args.get(1)) else { return Ok(Val::undefined()) };
        let input = if args.len() > 2 {
            if !run.background {
                return Ok(Val::undefined());
            }
            Some(vm_number(&args, 2)?)
        } else {
            None
        };
        if !run.scalar_property.as_ref().is_some_and(|p| {
            p.reference == id && p.storage.is_custom() == custom && p.key == key.as_ref()
        }) {
            run.flush_rna_scalars()?;
            run.flush_keyframes()?;
            let handle = run.refs.record(id)?;
            if may_be_animated(run, handle, true) {
                return Ok(Val::undefined());
            }
            let (value, storage) = if custom {
                let Some(value) = (match run.engine.idprop_stored_int(handle, &key) {
                    Ok(value) => value,
                    Err(error) if error.kind == ba_core::dom::RNA_INVALID => None,
                    Err(error) => return Err(error),
                }) else { return Ok(Val::undefined()) };
                (f64::from(value), ScalarProperty::CustomInt)
            } else {
                let Some((value, min, max)) = run.engine.bind_plain_float(handle, &key)?
                    else { return Ok(Val::undefined()) };
                (f64::from(value), ScalarProperty::PlainFloat { min, max })
            };
            run.scalar_property = Some(BoundScalarProperty {
                reference: id, handle, key: key.into_owned(), storage, value, original: value, writable: false,
            });
        }
        let property = run.scalar_property.as_mut().unwrap();
        if let Some(number) = input {
            let Some(value) = property.storage.encode(number) else { return Ok(Val::undefined()) };
            if !property.writable {
                if custom {
                    run.engine.validate_idprop_int_write(property.handle, &property.key)?;
                } else {
                    run.engine.validate_plain_float_write(property.handle, &property.key)?;
                }
                property.writable = true;
            }
            property.value = value;
        }
        Ok(if property.value.is_finite() { Val::num(property.value) } else { Val::null() })
    })
}

/// `ob['key']`: the custom property, or undefined when there is none.
fn idprop_get(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        let result = |reference, value| {
            HostValue::Array(vec![Some(HostValue::Bool(reference)), Some(value)])
        };
        match run.engine.idprop_pointer(handle, &key) {
            Ok(Some(Some(id))) => return Ok(result(true, wrap_record(run, id))),
            Ok(Some(None)) => return Ok(result(false, HostValue::Null)),
            Ok(None) => {}
            Err(error) if error.kind == ba_core::dom::RNA_INVALID => return Ok(HostValue::Undefined),
            Err(error) => return Err(error),
        }
        match run.engine.idprop_get(handle, &key) {
            Ok(value) => {
                let value = if may_be_animated(run, handle, true) {
                    let path = format!("[{}]", json!(key));
                    animated(run, handle, &path, value)
                } else {
                    value
                };
                Ok(result(false, HostValue::from_json(&value)))
            }
            Err(error) if error.code == BA_ERR_NOT_FOUND => Ok(HostValue::Undefined),
            // A record of a type that keeps no custom properties has none.
            Err(error) if error.kind == ba_core::dom::RNA_INVALID => Ok(HostValue::Undefined),
            Err(error) => Err(error),
        }
    })
}

fn idprop_set(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        if args.get(3).is_some_and(|v| !matches!(v, HostValue::Undefined)) {
            let target = run.refs.record(number(&args, 3)?)?;
            run.engine.idprop_set_pointer(handle, &key, target)?;
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        let value = match args.get(2) {
            None | Some(HostValue::Undefined) => {
                return Err(ShimError::value(
                    "cannot assign undefined to an ID property; pop(key) removes it",
                ));
            }
            Some(value) => to_json(value)?,
        };
        run.touched = true;
        run.engine.idprop_set(handle, &key, value)?;
        Ok(HostValue::Undefined)
    })
}

/// `record.id_data`: the data-block a record belongs to, itself for a data-block.
fn id_data(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let owner = run.engine.rna_id_data(handle)?;
        Ok(wrap_record(run, owner))
    })
}

/// `id.session_uid`: a number that names the data-block, or an owned record, for as long as the file is open.
fn session_uid(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let uid = if run.engine.value(handle)?.field("id.name").is_some() {
            run.engine.id_session_uid(handle)?
        } else { handle.token() };
        Ok(HostValue::Number(uid as f64))
    })
}

/// `__rna.idpropSetTyped(record, name, type, json)`: a custom property written as a double or
/// an array of doubles whatever the number looks like, which is how an operator's script body
/// sets a float property to a whole number.
fn idprop_set_typed(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        let tag = text(&args, 2)?;
        let parsed: Value = match args.get(3) {
            Some(HostValue::String(text)) => serde_json::from_str(&text.to_string_lossy())
                .map_err(|_| ShimError::value("idpropSetTyped: the value is not JSON"))?,
            Some(value) => to_json(value)?,
            None => Value::Null,
        };
        let double = |value: &Value| {
            value
                .as_f64()
                .filter(|number| number.is_finite())
                .map(|number| json!(number))
                .ok_or_else(|| ShimError::value("idpropSetTyped: expected a finite number"))
        };
        let value = match (tag.as_str(), &parsed) {
            ("double", value) => double(value)?,
            ("double_array", Value::Array(items)) => {
                Value::Array(items.iter().map(double).collect::<Rna<_>>()?)
            }
            _ => {
                return Err(ShimError::value(format!(
                    "idpropSetTyped: '{tag}' is not double or double_array with a matching value"
                )));
            }
        };
        run.touched = true;
        run.engine.idprop_set(handle, &key, value)?;
        Ok(HostValue::Undefined)
    })
}

fn idprop_remove(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        run.engine.idprop_remove(handle, &text(&args, 1)?)?;
        Ok(HostValue::Undefined)
    })
}

fn idprop_keys(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        match run.engine.idprop_keys(handle) {
            Ok(keys) => Ok(HostValue::from_json(&json!(keys))),
            Err(error) if error.kind == ba_core::dom::RNA_INVALID => Ok(HostValue::array([])),
            Err(error) => Err(error),
        }
    })
}

fn select_set(args: Vec<HostValue>) -> Host {
    step("select_set", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let on = matches!(args.get(1), Some(HostValue::Bool(true)));
        if let Some(layer) = optional_record_arg(run, args.get(2))? {
            run.engine.set_object_selected_in_layer(handle, layer, on)?;
        } else {
            run.engine.set_object_selected(handle, on)?;
        }
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn select_get(args: Vec<HostValue>) -> Host {
    step("select_get", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let selected = if let Some(layer) = optional_record_arg(run, args.get(1))? {
            run.engine.object_selected_in_layer(handle, layer)?
        } else {
            run.engine.object_selected(handle)?
        };
        Ok(HostValue::Bool(selected))
    })
}

fn optional_record_arg(run: &Run<'_>, arg: Option<&HostValue>) -> Rna<Option<Handle>> {
    match arg {
        Some(HostValue::Number(id)) => run.refs.record(*id).map(Some),
        Some(HostValue::Null | HostValue::Undefined) | None => Ok(None),
        _ => record_of(run, arg).map(Some),
    }
}

fn object_base_state(args: Vec<HostValue>) -> Host {
    step("object_visibility", |run| {
        let object = run.refs.record(number(&args, 0)?)?;
        let layer = match optional_record_arg(run, args.get(2))? { Some(layer) => layer, None => run.engine.view_layer()? };
        let result = match text(&args, 1)?.as_str() {
            "hide_get" => run.engine.object_base_hidden(object, layer, None)?,
            "hide_set" => {
                let Some(HostValue::Bool(hidden)) = args.get(3) else { return Err(ShimError::value("expected a boolean")); };
                run.engine.object_base_hidden(object, layer, Some(*hidden))?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "visible_get" => run.engine.object_base_visible(object, layer, optional_record_arg(run, args.get(3))?)?,
            _ => return Err(ShimError::value("unknown base visibility operation")),
        };
        Ok(HostValue::Bool(result))
    })
}

fn active(_: Vec<HostValue>) -> Host {
    step("active", |run| {
        Ok(match run.engine.active_object() {
            Some(handle) => wrap_record(run, handle),
            None => HostValue::Number(-1.),
        })
    })
}

fn set_active(args: Vec<HostValue>) -> Host {
    step("active", |run| {
        let target = match reference_of(run, args.first())? {
            Some(RnaRef::Record(handle)) => Some(handle),
            Some(_) => return Err(ShimError::value("expected an object or null")),
            None => None,
        };
        let layer = run.engine.view_layer()?;
        run.engine.set_view_layer_active_object(layer, target)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn forward_evaluation_warnings(run: &mut Run<'_>) {
    for warning in run.engine.warnings() {
        if run.warnings.len() >= 20 {
            break;
        }
        if !run.warnings.contains(warning) {
            run.warnings.push(warning.clone());
        }
    }
}

/// The plural bpy.data names its collection of a kind by.
pub(super) fn plural(kind: Kind) -> Option<&'static str> {
    Some(match kind {
        Kind::Scene => "scenes",
        Kind::Object => "objects",
        Kind::Mesh => "meshes",
        Kind::Material => "materials",
        Kind::LineStyle => "linestyles",
        Kind::Camera => "cameras",
        Kind::Light => "lights",
        Kind::Collection => "collections",
        Kind::Armature => "armatures",
        Kind::Action => "actions",
        Kind::World => "worlds",
        Kind::ShaderNodeTree => "node_groups",
        Kind::Image => "images",
        Kind::Text => "texts",
        Kind::Font => "fonts",
        Kind::Volume => "volumes",
        Kind::Curve => "curves",
        Kind::Curves => "hair_curves",
        Kind::CacheFile => "cache_files",
        Kind::GreasePencil => "grease_pencils",
        Kind::ParticleSettings => "particles",
        Kind::Texture => "textures",
        _ => return None,
    })
}

/// `vector[n] = value` on a live property: one element, so a driver or a key on another
/// element of the same property does not stand in its way.
fn set_element(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        let index = number(&args, 2)?;
        let value = match args.get(3) {
            Some(value) => to_json(value).map_err(|error| at(run, &reference, &key, error))?,
            None => return Err(ShimError::value("cannot assign undefined")),
        };
        let RnaRef::Record(handle) = &reference else {
            return Err(ShimError::read_only(key));
        };
        let current = run
            .engine
            .get_json(*handle, &key)
            .map_err(|error| at(run, &reference, &key, error))?;
        let Some(length) = current.as_array().map(Vec::len) else {
            return Err(at(
                run,
                &reference,
                &key,
                ShimError::value("not an array property"),
            ));
        };
        if index < 0. || index.fract() != 0. || index >= length as f64 {
            return Err(at(
                run,
                &reference,
                &key,
                ShimError::range(format!("index {index} outside its {length} elements")),
            ));
        }
        let index = index as usize;
        // Checking one channel is reserved for a data-block that its RNA
        // collection can address by name. Other records are written whole.
        let record = run.engine.value(*handle)?;
        let kind = run.engine.kind(*handle)?;
        let collection = record.field("id.name").and_then(|_| plural(kind));
        let named = collection.is_some()
            && run.engine.find(kind, record.id_name()).ok() == Some(*handle);
        let result = if named && (key.contains(['.', '[', ']']) || key.trim() != key) {
            let mut name = String::new();
            for ch in record.id_name().chars() {
                if matches!(ch, '"' | '\\') {
                    name.push('\\');
                }
                name.push(ch);
            }
            let path = format!("{}[\"{name}\"].{key}[{index}]", collection.unwrap());
            run.engine.rna_set_any_json(&path, &value.to_string()).map(|_| ())
        } else {
            let mut whole = current;
            whole[index] = value;
            if named {
                run.engine.set_json_element(*handle, &key, whole, index as i32)
            } else {
                run.engine.set_json(*handle, &key, whole)
            }
        };
        result.map_err(|error| at(run, &reference, &key, error))?;
        run.touched = true;
        run.wrote = true;
        hold(run, *handle, &key, index as i32);
        Ok(HostValue::Undefined)
    })
}

/// The material in each slot of an object or a mesh, null for an empty slot.
fn material_slots(args: Vec<HostValue>) -> Host {
    step("material_slots", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let slots = run.engine.material_slots(handle)?;
        let slots: Vec<HostValue> = slots
            .into_iter()
            .map(|slot| match slot {
                Some(material) => wrap_record(run, material),
                None => HostValue::Null,
            })
            .collect();
        Ok(HostValue::array(slots))
    })
}

/// Remove a slot, returning its previous value.
fn material_slot_pop(args: Vec<HostValue>) -> Host {
    step("IDMaterials.pop", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let slots = run.engine.material_slots(handle)?;
        let i = material_index(number(&args, 1)?, slots.len())?;
        let prior = slots[i];
        run.engine.remove_material_slot(handle, i)?;
        run.touched = true;
        Ok(prior.map_or(HostValue::Null, |h| wrap_record(run, h)))
    })
}

fn material_index(index: f64, len: usize) -> Rna<usize> {
    let normalized = if index < 0. { index + len as f64 } else { index };
    if normalized.fract() == 0. && normalized >= 0. && normalized < len as f64 {
        Ok(normalized as usize)
    } else {
        Err(ShimError::new(
            ba_core::dom::BA_ERR_INVALID_ARG,
            "RNA_INDEX",
            format!("material slot index {index} is out of range"),
        ))
    }
}

/// Get or set `MaterialSlot.link` (`"DATA"` / `"OBJECT"`).
fn material_slot_link(args: Vec<HostValue>) -> Host {
    step("material_slots", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let index = number(&args, 1)? as usize;
        if args.len() <= 2 || matches!(args.get(2), Some(HostValue::Undefined)) {
            let link = run.engine.material_slot_link(handle, index)?;
            return Ok(HostValue::String(link.into()));
        }
        let link = text(&args, 2)?;
        run.touched = true;
        run.engine.set_material_slot_link(handle, index, &link)?;
        Ok(HostValue::Undefined)
    })
}

fn geometry_viewer(args: Vec<HostValue>) -> Host {
    step("Object.evaluated_viewer_geometry", |run| {
        let object = run.refs.record(number(&args, 0)?)?;
        let raw = text_ref(&args, 1)?;
        let geometry = run.engine.evaluated_viewer_geometry(object, serde_json::from_str(&raw)?)?;
        Ok(HostValue::String(geometry.to_string().into()))
    })
}

fn geometry_set(args: Vec<HostValue>) -> Host {
    step("Object.evaluated_geometry", |run| {
        let object = run.refs.record(number(&args, 0)?)?;
        let Some(geometry) = run.engine.evaluated_geometry_components(object)? else {
            return Ok(HostValue::Null);
        };
        let count = geometry.instances.as_ref().map_or(0, |instance| instance.handles.len());
        let columns = geometry.instances.map(|instance| super::host::sync(move |args, _| -> Host {
            use super::bulk::{f32_array, i32_array};
            let name = text_ref(&args, 0).map_err(|error| thrown(&error))?;
            let row = match args.get(1) {
                Some(HostValue::Number(index)) => Some(*index as usize),
                _ => None,
            };
            Ok(match (name.as_ref(), row) {
                ("position", Some(i)) => instance.transforms.get(i).map(|m| {
                    HostValue::array(m.w_axis.truncate().to_array().map(|f| HostValue::Number(f.into())))
                }).unwrap_or(HostValue::Undefined),
                (".reference_index", Some(i)) => instance.handles.get(i)
                    .map_or(HostValue::Undefined, |&index| HostValue::Number(index.into())),
                ("instance_transform", Some(i)) => instance.transforms.get(i).map(|m| {
                    HostValue::array(m.transpose().to_cols_array_2d().map(|row| {
                        HostValue::array(row.map(|f| HostValue::Number(f.into())))
                    }))
                }).unwrap_or(HostValue::Undefined),
                ("position", None) => f32_array(&instance.transforms.iter()
                    .flat_map(|m| m.w_axis.truncate().to_array()).collect::<Vec<_>>()),
                (".reference_index", None) => i32_array(&instance.handles),
                ("instance_transform", None) => f32_array(&instance.transforms.iter()
                    .flat_map(|m| m.transpose().to_cols_array()).collect::<Vec<_>>()),
                _ => HostValue::Undefined,
            })
        })).map_or(HostValue::Null, HostValue::Function);
        Ok(HostValue::object([
            ("layout", HostValue::from(geometry.layout.to_string())),
            ("count", HostValue::Number(count as f64)),
            ("columns", columns),
        ]))
    })
}

fn studio_link_search(args: Vec<HostValue>) -> Host {
    step("NodeTree.studio_link_search", |run| {
        let tree = run.refs.record(number(&args, 0)?)?;
        let socket = run.refs.record(number(&args, 1)?)?;
        let names = super::ops::studio_link_search(run.engine, tree, socket)?;
        Ok(HostValue::Array(names.into_iter().map(|name| Some(HostValue::String(name.into()))).collect()))
    })
}

/// Read a `ShaderNodeValToRGB` node's ColorRamp as JSON string.
fn color_ramp_get(args: Vec<HostValue>) -> Host {
    step("ColorRamp", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        let (interp, mode, hue, stops) = run.engine.read_color_ramp(node)?;
        let out = serde_json::json!({
            "interpolation": interp,
            "color_mode": mode,
            "hue_interpolation": hue,
            "elements": stops
                .into_iter()
                .map(|(p, c)| serde_json::json!({"position": p, "color": c}))
                .collect::<Vec<_>>(),
        });
        Ok(HostValue::String(out.to_string().into()))
    })
}

/// Write a `ShaderNodeValToRGB` node's ColorRamp from JSON string.
fn color_ramp_set(args: Vec<HostValue>) -> Host {
    step("ColorRamp", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        let raw = text(&args, 1)?;
        let v: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| ShimError::value(e.to_string()))?;
        let interp = v["interpolation"].as_str().unwrap_or("LINEAR");
        let mode = v["color_mode"].as_str().unwrap_or("RGB");
        let hue = v["hue_interpolation"].as_str().unwrap_or("NEAR");
        let mut stops = Vec::new();
        if let Some(arr) = v["elements"].as_array() {
            for item in arr {
                let pos = item["position"].as_f64().unwrap_or(0.0) as f32;
                let col = item["color"].as_array().ok_or_else(|| ShimError::value("color"))?;
                if col.len() != 4 {
                    return Err(ShimError::value("color requires 4 floats"));
                }
                stops.push((
                    pos,
                    [
                        col[0].as_f64().unwrap_or(0.0) as f32,
                        col[1].as_f64().unwrap_or(0.0) as f32,
                        col[2].as_f64().unwrap_or(0.0) as f32,
                        col[3].as_f64().unwrap_or(1.0) as f32,
                    ],
                ));
            }
        }
        run.touched = true;
        run.engine
            .set_color_ramp_full(node, interp, mode, hue, &stops)?;
        Ok(HostValue::Undefined)
    })
}

fn embedded_curve_field(args: &[HostValue], index: usize) -> Result<Option<&'static str>, ShimError> {
    match optional_text(args, index).as_deref() {
        None => Ok(None),
        Some("render.motion_blur_shutter_curve") => Ok(Some("r.mblur_shutter_curve")),
        Some(path) => Err(ShimError::missing(path)),
    }
}

/// Read a `CurveMapping` node's curves as JSON string.
fn curve_mapping_get(args: Vec<HostValue>) -> Host {
    step("CurveMapping", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        let field = embedded_curve_field(&args, 1)?;
        let (use_clip, extend, clip, curves) = run.engine.read_curve_mapping_at(node, field)?;
        let out = serde_json::json!({
            "use_clip": use_clip,
            "extend": extend,
            "clip": clip,
            "curves": curves
                .into_iter()
                .map(|pts| {
                    pts.into_iter()
                        .map(|(x, y, flag)| {
                            let ht = if flag & 2 != 0 {
                                "VECTOR"
                            } else if flag & 4 != 0 {
                                "AUTO_CLAMPED"
                            } else {
                                "AUTO"
                            };
                            serde_json::json!({"x": x, "y": y, "handle_type": ht, "flag": flag})
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>(),
        });
        Ok(HostValue::String(out.to_string().into()))
    })
}

fn curve_mapping_init(args: Vec<HostValue>) -> Host {
    step("CurveMapping.initialize", |run| {
        let h = run.refs.record(number(&args, 0)?)?;
        run.engine.ensure_curve_mapping(h)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

/// Write a `CurveMapping` node's curves from JSON string.
fn curve_mapping_set(args: Vec<HostValue>) -> Host {
    step("CurveMapping", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        let raw = text(&args, 1)?;
        let v: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| ShimError::value(e.to_string()))?;
        let use_clip = v["use_clip"].as_bool().unwrap_or(true);
        let extend = v["extend"].as_str().unwrap_or("EXTRAPOLATED");
        let mut curves = Vec::new();
        if let Some(arr) = v["curves"].as_array() {
            for c in arr {
                let mut pts = Vec::new();
                if let Some(parr) = c.as_array() {
                    for pt in parr {
                        let f = |key| pt[key].as_f64().map(|v| v as f32).filter(|v| v.is_finite())
                            .ok_or_else(|| ShimError::value("expected finite curve point coordinates"));
                        let flag = match pt["handle_type"].as_str() {
                            Some("VECTOR") => 2,
                            Some("AUTO_CLAMPED") => 4,
                            Some("AUTO") => 0,
                            _ => return Err(ShimError::value("unknown curve point handle type")),
                        };
                        pts.push((f("x")?, f("y")?, (pt["flag"].as_i64().unwrap_or(0) as i16 & !6) | flag));
                    }
                }
                curves.push(pts);
            }
        }
        run.touched = true;
        let field = embedded_curve_field(&args, 2)?;
        run.engine.write_curve_mapping_at(node, field, use_clip, extend, &curves)?;
        Ok(HostValue::Undefined)
    })
}

/// Put a material (or none) in a slot; with no slot index, in a new slot.
fn material_slot_set(args: Vec<HostValue>) -> Host {
    step("material_slots", |run| {
        let handle = match run.refs.get(number(&args, 0)?)? {
            RnaRef::Record(handle) => handle,
            RnaRef::Children(handle, key) if key == "materials" => handle,
            _ => return Err(ShimError::value("expected a material slot or collection")),
        };
        // A material or null: anything else is refused rather than read as none.
        let not_material = || ShimError::value("a material slot takes a material or null");
        let material = match args.get(2) {
            Some(HostValue::Null) => None,
            Some(HostValue::Number(id)) => {
                let material = run.refs.record(*id).map_err(|_| not_material())?;
                run.engine.value(material)?;
                if run.engine.kind(material)? != Kind::Material {
                    return Err(not_material());
                }
                Some(material)
            }
            _ => return Err(not_material()),
        };
        // Slots are a mesh's, and a mesh object's: no other object holds one.
        let owner = run.engine.value(handle)?;
        if run.engine.kind(handle)? == Kind::Object && owner.int("type") != 1 {
            return Err(ShimError::read_only(
                "only a mesh object holds material slots",
            ));
        }
        let linked = owner.ptr("id.lib") != 0;
        match args.get(1) {
            Some(HostValue::Number(index)) => {
                let index = material_index(*index, run.engine.material_slots(handle)?.len())?;
                run.engine.set_material_slot(handle, index, material)?;
            }
            Some(HostValue::Null) => match material {
                Some(material) => run.engine.append_material(handle, material)?,
                // No slot to clear: nothing is written, but a linked object is still not
                // one to write.
                None if linked => {
                    return Err(ShimError::linked(
                        "linked datablock: create a local override first",
                    ));
                }
                None => return Ok(HostValue::Undefined),
            },
            _ => return Err(ShimError::value("a material slot is a whole number")),
        }
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

/// Before an operator whose body is JavaScript: keep the document, so one that fails leaves
/// nothing of itself.
fn operator_begin(args: Vec<HostValue>) -> Host {
    step("bpy.ops", |run| {
        if run.operators.len() >= 16 {
            return Err(ShimError::unsupported(
                "bpy.ops: operators call each other more than 16 deep",
            ));
        }
        let record = if let Some(HostValue::String(id)) = args.first() {
            super::ops::script_repeat_eligible(run, &id.to_string_lossy())
        } else { false };
        if record { run.flush_keyframes()?; }
        run.operators.push(run.engine.checkpoint());
        Ok(HostValue::Bool(record))
    })
}

/// After it: done (true) keeps what it did, anything else puts the document back.
fn operator_end(args: Vec<HostValue>) -> Host {
    let outcome = with_run(|run| {
        let Some(before) = run.operators.pop() else {
            return Ok(HostValue::Undefined);
        };
        if !matches!(args.first(), Some(HostValue::Bool(true))) {
            run.engine.restore(&before).map_err(|e| thrown(&e))?;
        } else if let [_, HostValue::String(id), HostValue::String(arguments), HostValue::String(context), rest @ ..] = args.as_slice() {
            let arguments = serde_json::from_str(&arguments.to_string_lossy()).map_err(|e| thrown(&ShimError::value(e)))?;
            let context = serde_json::from_str(&context.to_string_lossy()).map_err(|e| thrown(&ShimError::value(e)))?;
            let remember=if matches!(rest.first(),Some(HostValue::Bool(true))) {
                super::ops::remember_python_repeat
            } else {super::ops::remember_script_repeat};
            remember(run,id.to_string(),arguments,context,before).map_err(|e|thrown(&e))?;
        }
        Ok(HostValue::Undefined)
    });
    outcome.unwrap_or_else(|| Err(not_serving("bpy.ops")))
}

fn operator_repeat_script_begin(args: Vec<HostValue>) -> Host {
    with_run(|run| {
        if run.cancelled() { return Err(HostValue::Interrupt); }
        let operator=args.get(1).and_then(HostValue::as_str).unwrap_or("ed.undo_redo");
        if !matches!(operator,"ed.undo_redo"|"screen.repeat_last"|"screen.repeat_history") {
            return Err(thrown(&ShimError::value("invalid repeat operator")));
        }
        let props=match args.get(2).and_then(HostValue::as_str) {
            Some(props)=>serde_json::from_str(props).map_err(|e|thrown(&ShimError::value(e)))?,
            None=>serde_json::Map::new(),
        };
        if let Some(error) = run.policy.operator_arguments_refusal(operator, &props) {
            return Err(refused(run, error));
        }
        let overrides = match args.first() {
            Some(HostValue::String(overrides)) => serde_json::from_str(&overrides.to_string_lossy()).map_err(|e| thrown(&ShimError::value(e)))?,
            _ => serde_json::Map::new(),
        };
        let replay=if operator=="ed.undo_redo" {
            super::ops::begin_script_repeat(run,&overrides)
        } else {
            super::ops::screen_script_repeat(run,operator,&props,&overrides)
        };
        Ok(replay.map_err(|e|thrown(&e))?.map_or(HostValue::Null,|record|HostValue::from_json(&record)))
    }).unwrap_or_else(|| Err(not_serving("bpy.ops.ed.undo_redo")))
}

fn operator_repeat_script_end(args: Vec<HostValue>) -> Host {
    step("bpy.ops.ed.undo_redo", |run| {
        super::ops::finish_script_repeat(run, matches!(args.first(), Some(HostValue::Bool(true))))?;
        Ok(HostValue::Undefined)
    })
}

/// A data function this engine does not run: the policy's refusal when the run may not call
/// it, else that it is not here.
fn function_refuse(args: Vec<HostValue>) -> Host {
    let outcome = with_run(|run| {
        let ty = text(&args, 0).map_err(|e| thrown(&e))?;
        let name = text(&args, 1).map_err(|e| thrown(&e))?;
        if let Some(error) = run.policy.function_refusal(&ty, &name) {
            return Err(refused(run, error));
        }
        // Asked only whether the run may: the function is this host's own.
        if matches!(args.get(2), Some(HostValue::Bool(true))) {
            return Ok(HostValue::Undefined);
        }
        Err(thrown(&ShimError::unsupported(format!(
            "{ty}.{name} is not available on this engine"
        ))))
    });
    outcome.unwrap_or_else(|| Err(not_serving("D")))
}

/// The policy's word on an operator whose body runs in JavaScript, before it runs.
fn operator_check(args: Vec<HostValue>) -> Host {
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        let op = text(&args, 0).map_err(|e| thrown(&e))?;
        let op = super::origin::canonical_operator(&op);
        let kwargs: serde_json::Map<String, Value> = match args.get(1) {
            Some(HostValue::String(text)) => {
                serde_json::from_str(&text.to_string_lossy()).unwrap_or_default()
            }
            _ => serde_json::Map::new(),
        };
        if let Some(error) = run.policy.operator_arguments_refusal(&op, &kwargs) {
            return Err(refused(run, error));
        }
        if !matches!(args.get(2), Some(HostValue::Bool(true))) {
            run.touched = true;
        }
        Ok(HostValue::Bool(true))
    });
    outcome.unwrap_or_else(|| Err(not_serving("bpy.ops")))
}

fn text_get(args: Vec<HostValue>) -> Host {
    step("Text", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        Ok(HostValue::from(run.engine.text_string(handle)?))
    })
}

fn text_set(args: Vec<HostValue>) -> Host {
    step("Text", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        run.engine.set_text_string(handle, &text(&args, 1)?)?;
        Ok(HostValue::Undefined)
    })
}

fn float_column(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

/// A report-list warning of an operator, kept for the run's result.
fn warn(args: Vec<HostValue>) -> Host {
    step("bpy.ops", |run| {
        let op = text(&args, 0)?;
        let lines: Vec<String> = serde_json::from_str(&text(&args, 1)?).unwrap_or_default();
        for line in lines {
            if matches!(args.get(2),Some(HostValue::Bool(true))) {
                run.engine.record_info_report(format!("bpy.ops.{op}: {line}"),"WARNING",None);
            }
            if run.warnings.len() < 20 {
                run.warnings.push(format!("bpy.ops.{op}: {line}"));
            }
        }
        Ok(HostValue::Undefined)
    })
}

fn resolve_ncase(args: Vec<HostValue>) -> Host {
    use std::path::{Path, PathBuf};

    fn found(path: &Path, allowed: &impl Fn(&Path) -> bool) -> Option<PathBuf> {
        let mut pending = Vec::new();
        let mut parent = path;
        loop {
            if parent.as_os_str().is_empty() {
                parent = Path::new(".");
            }
            if !allowed(parent) {
                return None;
            }
            if parent.exists() {
                break;
            }
            pending.push(parent.file_name()?);
            parent = parent.parent()?;
        }
        let mut fixed = parent.to_owned();
        for component in pending.into_iter().rev() {
            let exact = fixed.join(component);
            if allowed(&exact) && exact.exists() {
                fixed = exact;
                continue;
            }
            let lower = component.to_str()?.to_lowercase();
            fixed = std::fs::read_dir(&fixed).ok()?.filter_map(Result::ok).find_map(|entry| {
                let name = entry.file_name();
                if name.to_str()?.to_lowercase() != lower {
                    return None;
                }
                let path = entry.path();
                allowed(&path).then_some(path)
            })?;
        }
        Some(fixed)
    }

    with_run(|run| {
        if run.policy.confined() {
            let error = super::origin::denied(
                "call bpy.path.resolve_ncase",
                run.policy.origin,
                "it reads directory entries",
            );
            return Err(refused(run, error));
        }
        let raw = text(&args, 0).map_err(|e| thrown(&e))?;
        if raw.is_empty() {
            return Ok(HostValue::from(raw));
        }
        let path = Path::new(&raw);
        let allowed = |path: &Path| {
            run.policy.root.is_none()
                || path.to_str().is_some_and(|s| run.jail.resolve("resolve_ncase", s, false).is_ok())
        };
        let start = if run.policy.root.is_some() {
            run.jail.resolve("resolve_ncase", &raw, false)
                .map_err(|e| thrown(&ShimError::value(e)))?
        } else {
            path.to_owned()
        };
        if allowed(&start) && start.exists() {
            return Ok(HostValue::from(raw));
        }
        let Some(path) = found(&start, &allowed) else {
            return Ok(HostValue::from(raw));
        };
        let mut path = path.as_path();
        if Path::new(&raw).is_relative() {
            let base = run.jail.root.as_deref().unwrap_or_else(|| Path::new("."));
            path = path.strip_prefix(base).unwrap_or(path);
        }
        let mut fixed = path.to_string_lossy().into_owned();
        if raw.starts_with("./") || cfg!(windows) && raw.starts_with(".\\") {
            fixed.insert_str(0, &raw[..2]);
        }
        let suffix = &raw[raw.trim_end_matches(std::path::is_separator).len()..];
        fixed.push_str(suffix);
        Ok(HostValue::from(fixed))
    }).unwrap_or_else(|| Err(not_serving("bpy.path.resolve_ncase")))
}

fn cwd(_: Vec<HostValue>) -> Host {
    Ok(HostValue::from(
        std::env::current_dir()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default(),
    ))
}

type Direct = for<'a> fn(&mut HostCtx<'a>, Args<'a>) -> Result<Val<'a>, Val<'a>>;
type Plain = fn(Vec<HostValue>) -> Host;

fn name_arg<'a>(cx: &mut HostCtx<'a>, args: &Args<'a>) -> Result<String, Val<'a>> {
    match cx.text(args.get(0)) {
        Some(name) => Ok(name.into_owned()),
        None => Err(cx.error("expected a name")),
    }
}

fn host_items<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    cx.host_items_with_delete(args.get(0), args.get(1), args.get(2), args.get(3))
}

fn clone_template<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    if args.len() == 1 {
        cx.clone_object_template(args.get(0))
    } else {
        cx.clone_host_item(args.get(0), args.get(1), args.get(2))
    }
}

fn item_state<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    Ok(cx.host_item_state(args.get(0)))
}

fn cached_wrapper<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let namespace = vm_number(&args, 0).map_err(|error| cx.type_error(&error.message))? as u32;
    let key = vm_number(&args, 1).map_err(|error| cx.type_error(&error.message))? as u32;
    let value = args.get(2);
    if value.is_undefined() {
        return Ok(cx.weak_object(namespace, key).unwrap_or_else(Val::undefined));
    }
    cx.intern_weak_object(namespace, key, value);
    Ok(value)
}

fn wrap_rna<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let arg = args.get(0);
    if let Some(handle) = arg.as_f64().filter(|&h| h >= 0.) {
        let handle = if handle >= 2. * REF_TAG {
            handle - 2. * REF_TAG
        } else if handle >= REF_TAG {
            handle - REF_TAG
        } else {
            handle
        };
        if let Some(value) = cx.weak_object(0, handle as u32) {
            return Ok(value);
        }
    }
    let make = cx.weak_object(WRAPPER_INTERNALS, 2)
        .ok_or_else(|| cx.error("missing RNA wrapper factory"))?;
    cx.call(make, Val::undefined(), &[arg])
}

fn typed_wrapper<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let handle = vm_number(&args, 0).map_err(|error| cx.type_error(&error.message))?;
    wrap_typed(cx, handle, args.get(1))
}

fn wrap_typed<'a>(cx: &mut HostCtx<'a>, handle: f64, template: Val<'a>) -> Result<Val<'a>, Val<'a>> {
    if let Some(value) = cx.weak_object(0, handle as u32) {
        return Ok(value);
    }
    let value = cx.clone_with_number(template, "__h", handle)?;
    cx.intern_weak_object(0, handle as u32, value);
    Ok(value)
}

fn next_object<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let items = args.get(0);
    let index = vm_number(&args, 1).map_err(|error| cx.type_error(&error.message))? as u32;
    if cx.array_len(items).is_none_or(|len| index as usize >= len) {
        return Ok(cx.iterator_result(Val::undefined(), true));
    }
    let item = cx.get_index(items, index)?;
    let value = match item.as_f64() {
        Some(h) if (REF_TAG..2. * REF_TAG).contains(&h) => wrap_typed(cx, h - REF_TAG, args.get(2))?,
        _ => cx.call(args.get(3), Val::undefined(), &[item])?,
    };
    Ok(cx.iterator_result(value, false))
}

fn global_get<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let name = name_arg(cx, &args)?;
    cx.get_global(&name)
}

fn global_set<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let name = name_arg(cx, &args)?;
    cx.set_global(&name, args.get(1))?;
    Ok(Val::undefined())
}

/// mathutils' Vector constructor without a copy of its arguments.
fn vector<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let rna = cx.get_global("__rna")?;
    let make = cx.get(rna, if args.len() == 1 { "makeVectorOne" } else { "makeVector" })?;
    cx.forward(make, Val::undefined(), args)
}

fn snapshot_data<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let Some(value) = cx.fixed_data_property(args.get(0), args.get(1)) else {
        return Ok(Val::undefined());
    };
    step_vm_publish(cx, Some(super::host::Boundary::Document), |_, _| Ok(value))
}

fn snapshot_iterator_result<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let state = args.this();
    if with_run(|run| !run.apidata_graphs.is_active()).unwrap_or(false) {
        let iterator = cx.get_index(state, 0)?;
        let value = step_vm_publish(cx, Some(super::host::Boundary::Document), |cx, _| {
            Ok(cx.step_numeric_iterator(iterator).unwrap_or_else(Val::undefined))
        })?;
        if !value.is_undefined() {
            return Ok(if value.is_null() { cx.iterator_result(Val::undefined(), true) }
                else { cx.iterator_result(value, false) });
        }
    }
    let fallback = cx.get_index(state, 1)?;
    cx.call(fallback, Val::undefined(), &[])
}

fn default_node_name(tree: &str, idname: &str) -> String {
    if let Some(name) = geometry::name(idname).or_else(|| render::name(idname)) {
        return name.into();
    }
    match idname {
        "NodeGroupInput" => "Group Input".into(),
        "NodeGroupOutput" => "Group Output".into(),
        "ShaderNodeGroup" | "CompositorNodeGroup" => "Group".into(),
        "ShaderNodeTexImage" => "Image Texture".into(),
        "ShaderNodeBsdfPrincipled" => "Principled BSDF".into(),
        "ShaderNodeVolumePrincipled" => "Principled Volume".into(),
        "ShaderNodeBsdfRefraction" => "Refraction BSDF".into(),
        "ShaderNodeBsdfAnisotropic" | "ShaderNodeBsdfGlossy" => "Glossy BSDF".into(),
        "ShaderNodeBsdfTranslucent" => "Translucent BSDF".into(),
        "ShaderNodeBsdfTransparent" => "Transparent BSDF".into(),
        "ShaderNodeCameraData" => "Camera Data".into(),
        "ShaderNodeNewGeometry" => "Geometry".into(),
        "ShaderNodeMapRange" => "Map Range".into(),
        "ShaderNodeOutputMaterial" => "Material Output".into(),
        "ShaderNodeOutputWorld" => "World Output".into(),
        "ShaderNodeBackground" => "Background".into(),
        "ShaderNodeEmission" => "Emission".into(),
        "ShaderNodeMixShader" => "Mix Shader".into(),
        "ShaderNodeNormalMap" => "Normal Map".into(),
        "ShaderNodeBump" => "Bump".into(),
        "ShaderNodeMapping" => "Mapping".into(),
        "ShaderNodeTexCoord" => "Texture Coordinate".into(),
        "ShaderNodeUVMap" => "UV Map".into(),
        "ShaderNodeValToRGB" => "Color Ramp".into(),
        "ShaderNodeCombineXYZ" => "Combine XYZ".into(),
        "ShaderNodeSeparateXYZ" => "Separate XYZ".into(),
        "ShaderNodeMath" => "Math".into(),
        "ShaderNodeVectorMath" => "Vector Math".into(),
        "ShaderNodeValue" => "Value".into(),
        _ => ba_core::dom::NativeEngine::blender_editor_node(tree, idname)
            .map_or(idname, |(name, _)| name)
            .into(),
    }
}

pub(super) fn populate_default_node_sockets(
    engine: &mut ba_core::dom::NativeEngine,
    tree: Handle,
    node: Handle,
    idname: &str,
) -> Rna<()> {
    if geometry::sockets(engine, tree, node, idname)? || render::sockets(engine, tree, node, idname)? {
        return Ok(());
    }
    if matches!(idname, "NodeGroupInput" | "NodeGroupOutput") {
        engine.sync_group_node_sockets(node, Some(tree))
    } else {
        engine.populate_stock_node_sockets(tree, node)
    }
}

/// Resolve a caller-authorized media path on disk (expanding `~` / `//` and confining to `run.jail`
/// when `script.run` was given a `root`). Never called for file-carried `.blend` programs.
pub(super) fn resolve_caller_media_path(run: &Run<'_>, raw_path: &str, what: &str) -> Rna<std::path::PathBuf> {
    media_file(caller_media_candidate(run, raw_path, what)?)
        .ok_or_else(|| missing_media(raw_path))
}

fn caller_media_candidate(run: &Run<'_>, raw_path: &str, what: &str) -> Rna<std::path::PathBuf> {
    if run.policy.confined() {
        return Err(ShimError::unsupported(
            "file access denied in confined script",
        ));
    }
    if raw_path.is_empty() {
        return Err(missing_media(raw_path));
    }
    let blend = run.engine.file_path();
    let expanded = crate::expand_path(raw_path, &blend)
        .map_err(|e| ShimError::unsupported(format!("Cannot read '{raw_path}': {}", e.message)))?;
    if expanded.starts_with("//") && !cfg!(windows) {
        return Err(ShimError::unsupported(format!(
            "Cannot read '{raw_path}': relative '//' path requires a saved .blend"
        )));
    }
    if run.policy.root.is_some() {
        return run.jail.resolve(what, &expanded, false)
            .map_err(|msg| ShimError::unsupported(format!("Cannot read '{raw_path}': {msg}")));
    }
    Ok(std::path::PathBuf::from(expanded))
}

fn media_file(path: std::path::PathBuf) -> Option<std::path::PathBuf> {
    path.is_file().then_some(path)
}

fn missing_media(raw_path: &str) -> ShimError {
    ShimError::new(ba_core::dom::BA_ERR_NOT_FOUND, ba_core::dom::RNA_CALL,
        format!("Error: Cannot read '{raw_path}': No such file or directory\n"))
}

fn basename_or(path: &str, fallback: &str) -> String {
    let trimmed = path.strip_prefix("//").unwrap_or(path);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

fn mark_asset(args: Vec<HostValue>) -> Host {
    step("ID.asset_mark", |run| {
        run.engine.asset_mark(run.refs.record(number(&args, 0)?)?)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn clear_asset(args: Vec<HostValue>) -> Host {
    step("ID.asset_clear", |run| {
        run.engine.asset_clear(run.refs.record(number(&args, 0)?)?)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn idprop_ui(args: Vec<HostValue>) -> Host {
    step("id_properties_ui", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        match args.get(2) {
            None | Some(HostValue::Undefined) => {
                return Ok(HostValue::from_json(&run.engine.idprop_ui_dict(handle, &key)?));
            }
            Some(HostValue::Null) => {
                run.engine.idprop_ui_clear(handle, &key)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            _ => {}
        }
        let raw: Value = match args.get(2) {
            Some(value @ HostValue::Object(_)) => to_json(value)?,
            _ => serde_json::from_str(&text(&args, 2)?)
                .map_err(|_| ShimError::invalid("id_properties_ui: invalid options"))?,
        };
        let map = raw
            .as_object()
            .ok_or_else(|| ShimError::invalid("id_properties_ui.update: expected an object"))?;
        run.touched = true;
        run.engine.idprop_ui_update(handle, &key, map)?;
        Ok(HostValue::Undefined)
    })
}

pub(super) fn resolve_operator_media_path(
    engine: &ba_core::dom::NativeEngine,
    raw_path: &str,
    what: &str,
) -> Rna<std::path::PathBuf> {
    try_operator_media_file(engine, raw_path, what)?.ok_or_else(|| missing_media(raw_path))
}

/// A missing caller-authorized input is distinct from unapproved access.
pub(super) fn try_operator_media_file(
    engine: &ba_core::dom::NativeEngine,
    raw_path: &str,
    what: &str,
) -> Rna<Option<std::path::PathBuf>> {
    if let Some(resolved) = with_run(|run| {
        let path = media_file(caller_media_candidate(run, raw_path, what)?);
        if let Some(path) = path.as_deref() {
            run.commands.media_imported(run.engine, Some(path));
        }
        Ok(path)
    }) {
        return resolved;
    }
    let expanded = crate::expand_path(raw_path, &engine.file_path())
        .map_err(|e| ShimError::unsupported(e.message))?;
    Ok(media_file(std::path::PathBuf::from(expanded)))
}

fn copy_id_fn(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        let cloned = run.engine.copy_id(handle)?;
        Ok(wrap_record(run, cloned))
    })
}

fn orphans_purge_fn(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let do_local = match args.first() {
            Some(HostValue::Bool(b)) => *b,
            _ => true,
        };
        let do_linked = match args.get(1) {
            Some(HostValue::Bool(b)) => *b,
            _ => true,
        };
        let do_rec = match args.get(2) {
            Some(HostValue::Bool(b)) => *b,
            _ => false,
        };
        run.touched = true;
        let removed = run.engine.orphans_purge(do_local, do_linked, do_rec)?;
        Ok(HostValue::Number(removed as f64))
    })
}

fn legacy_spline(args: Vec<HostValue>) -> Host {
    step("Spline", |run| {
        let h = run.refs.record(number(&args, 0)?)?;
        let op = text(&args, 1)?;
        let bezier = matches!(args.get(2), Some(HostValue::Bool(true)));
        let index = |i| match args.get(i) {
            Some(HostValue::Number(n)) if n.fract() == 0. && (0.0..=i32::MAX as f64).contains(n) => Ok(*n as usize),
            _ => Err(ShimError::range("expected a non-negative integer")),
        };
        match op.as_str() {
            "length" => Ok(HostValue::Number(f64::from(run.engine.legacy_spline_length(h, index(2)? as i32)?))),
            "count" => Ok(HostValue::Number(run.engine.legacy_point_count(h, bezier)? as f64)),
            "add" => {
                run.engine.legacy_points_add(h, bezier, index(3)?)?;
                run.touched = true;
                Ok(HostValue::Undefined)
            }
            "get" => Ok(HostValue::from_json(&run.engine.legacy_point_get(h, bezier, index(3)?, &text(&args, 4)?)?)),
            "set" => {
                let value = to_json(args.get(5).ok_or_else(|| ShimError::value("expected a spline point value"))?)?;
                run.engine.legacy_point_set(h, bezier, index(3)?, &text(&args, 4)?, value)?;
                run.touched = true;
                Ok(HostValue::Undefined)
            }
            _ => Err(ShimError::value("unknown spline operation")),
        }
    })
}

fn collection_clear_fn(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        run.touched = true;
        if let RnaRef::Children(owner, key) = &reference {
            let handled = match (run.engine.value(*owner)?.ty(), key.as_str()) {
                ("Object", "modifiers") => modifiers::clear(run, *owner, key)?,
                ("Curve", "splines") => { run.engine.legacy_spline_clear(*owner)?; true }
                ("Scene" | "ViewLayer", _) => render::clear(run, *owner, key)?,
                ("Object" | "bPoseChannel" | "bConstraint" | "bArmature" | "BoneCollection" | "FCurve" | "AnimData"
                | "NlaTrack" | "NlaStrip" | "bAction" | "ActionLayer" | "ActionStrip"
                | "ActionChannelBag", _) => animation::clear(run, *owner, key)?,
                _ => false,
            };
            if handled {
                return Ok(HostValue::Undefined);
            }
        }
        match &reference {
            RnaRef::Children(owner, key) => match key.as_str() {
                "materials" => run.engine.clear_materials(*owner)?,
                "nodes" => {
                    let nodes = run.engine.nodes(*owner)?;
                    for n in nodes.into_iter().rev() {
                        run.engine.remove_node(*owner, n)?;
                    }
                }
                "links" => {
                    let links = run.engine.links(*owner)?;
                    for l in links.into_iter().rev() {
                        run.engine.remove_link(*owner, l)?;
                    }
                }
                "timeline_markers" | "markers" => run.engine.timeline_markers_clear(*owner)?,
                "background_images" => {
                    for item in run.engine.collection_items(*owner, key)?.into_iter().rev() {
                        run.engine.api_camera_background_remove(*owner, item)?;
                    }
                }
                "vertex_groups" => {
                    run.engine.vertex_groups_remove(*owner, &[], true)?;
                }
                other => {
                    return Err(ShimError::unsupported(format!(
                        "{other}.clear() is not available on this engine"
                    )));
                }
            },
            _ => return Err(ShimError::invalid("clear() requires a child collection")),
        }
        Ok(HostValue::Undefined)
    })
}

fn node_tree_active_fn(args: Vec<HostValue>) -> Host {
    step("NodeTree", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let tree = match reference {
            RnaRef::Record(h) => h,
            RnaRef::Children(owner, _) => owner,
            _ => return Err(ShimError::invalid("expected a node tree")),
        };
        if args.len() <= 1 || matches!(args.get(1), Some(HostValue::Undefined)) {
            return Ok(match run.engine.node_tree_active_get(tree)? {
                Some(n) => wrap_record(run, n),
                None => HostValue::Number(-1.0),
            });
        }
        let target = match args.get(1) {
            Some(HostValue::Null) => None,
            other => Some(record_of(run, other)?),
        };
        run.touched = true;
        run.engine.node_tree_active_set(tree, target)?;
        Ok(HostValue::Undefined)
    })
}

fn curves_len_fn(args: Vec<HostValue>) -> Host {
    step("Curves", |run| {
        let cv = run.refs.record(number(&args, 0)?)?;
        let domain = optional_text(&args, 1).unwrap_or_else(|| "POINT".to_owned());
        let n = if domain == "CURVE" {
            run.engine.curves_curve_count(cv)?
        } else {
            run.engine.curves_point_count(cv)?
        };
        Ok(HostValue::Number(n as f64))
    })
}

fn curves_foreach<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let fail = |cx: &mut HostCtx<'a>, error: &ShimError| {
        let thrown = cx.error(&error.message);
        let code = cx.string(error.kind);
        let _ = cx.set(thrown, "code", code);
        thrown
    };
    let (Some(id), Some(attr_name), Some(domain), Some(width), Some(kind)) = (
        args.get(0).as_f64(),
        cx.text(args.get(1)).map(|t| t.into_owned()),
        cx.text(args.get(2)).map(|t| t.into_owned()),
        args.get(3).as_f64().map(|n| n as usize),
        cx.text(args.get(6)).map(|t| t.into_owned()),
    ) else {
        return Err(cx.error("cvforeach: invalid arguments"));
    };
    if kind != "Float32Array" {
        return Err(fail(
            cx,
            &ShimError::value("Curves foreach_get/set requires Float32Array"),
        ));
    }
    let write = args.get(5).as_bool() == Some(true);
    let arr_val = args.get(4);
    let outcome = with_run(|run| {
        let cv = run.refs.record(id)?;
        if write {
            let values: Vec<f32> = if let Some(bytes) = cx.bytes_mut(arr_val) {
                float_column(bytes)
            } else {
                return Err(ShimError::value("expected Float32Array"));
            };
            run.touched = true;
            run.engine
                .curves_attribute_set_floats(cv, &attr_name, &domain, width, &values)
        } else {
            let values = run
                .engine
                .curves_attribute_get_floats(cv, &attr_name, width)?;
            let Some(bytes) = cx.bytes_mut(arr_val) else {
                return Err(ShimError::value("expected Float32Array"));
            };
            if bytes.len() != values.len() * 4 {
                return Err(ShimError::value(format!(
                    "expected {} floats, got {}",
                    values.len(),
                    bytes.len() / 4
                )));
            }
            for (slot, val) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&values) {
                *slot = val.to_le_bytes();
            }
            Ok(())
        }
    });
    match outcome {
        Some(Ok(())) => Ok(Val::undefined()),
        Some(Err(e)) => Err(fail(cx, &e)),
        None => Err(cx.error("Curves: session not serving")),
    }
}

/// The `__rna` global: the engine steps `bpy.js` is written over.
fn repair_utf8(_args: Vec<HostValue>) -> Host {
    with_run(|run| {
        if run.policy.confined() {
            return Err(thrown(&ShimError::unsupported("A program the .blend carries may not repair file strings")));
        }
        let report = run.engine.repair_utf8().map_err(|e| thrown(&e))?;
        run.touched |= report["changed"].as_u64().is_some_and(|count| count != 0);
        Ok(HostValue::from_json(&report))
    }).unwrap_or_else(|| Err(not_serving("text repair")))
}

fn python_active_armature_bone(args: Vec<HostValue>) -> Host {
    step("Armature.bones.active", |run| {
        let armature = run.refs.record(number(&args, 0)?)?;
        Ok(run.engine.armature_active_bone(armature)?
            .map_or(HostValue::Null, |bone| wrap_record(run, bone)))
    })
}

pub(super) fn python_call(run: &mut Run<'_>, name: &str, args: Vec<HostValue>) -> Host {
    let native: Plain = match name {
        "root" => root, "info" => info, "get" => get, "set" => set,
        "len" => len, "at" => item_at, "key" => python_item_named, "items" => python_items,
        "make" => create, "remove" => remove, "link" => link, "unlink" => unlink,
        "pg" => idprop_get, "ps" => idprop_set, "pdel" => idprop_remove, "pk" => idprop_keys,
        "idpui" => idprop_ui, "iddata" => id_data, "idpropSetTyped" => idprop_set_typed,
        "sel" => select_set, "selget" => select_get, "active" => active, "setactive" => set_active,
        "basevis" => object_base_state,
        "text" => text_get, "settext" => text_set, "uid" => session_uid,
        "copyid" => copy_id_fn, "collclear" => collection_clear_fn, "msset" => material_slot_set, "ntact" => node_tree_active_fn,
        "adtclear" => python_animation_clear,
        "sysprop" => python_system_property,
        "operator_available" => super::ops::has,
        "active_armature_bone" => python_active_armature_bone,
        "meshcolumn" => mesh_edit::python_column, "pydata" => mesh_edit::python_pydata,
        "imgsave" => apidata::python_image_save,
        "xr" => xr::call,
        "lib" => library::library, "libid" => library::library_id, "libwrite" => library::library_write,
        "librecord" => library::library_record,
        "assetmark" => mark_asset, "assetclear" => clear_asset,
        // Explicitly expose the supported operations, not the whole dispatcher.
        "apidatameta" if args.first().and_then(HostValue::as_str).is_some_and(|table|
            matches!(table, "type" | "bpy_type" | "bpy_type_base" | "type_names")) =>
            apidata::metadata,
        "apidata" if args.first().and_then(HostValue::as_str).is_some_and(|op|
            matches!(op, "graph_ensure" | "graph_update" | "asset_generate_preview" | "user_clear" | "id_type"
                | "text_pos" | "text_select" | "text_write" | "text_region" | "text_modified")) =>
            apidata::call,
        _ => [animation::PLAIN, mesh_edit::PLAIN, modifiers::PLAIN, geometry::PLAIN, apimesh::PLAIN, render::PLAIN]
            .into_iter().flatten().find_map(|(id, body)| (*id == name).then_some(*body))
            .ok_or_else(|| thrown(&ShimError::unsupported(format!("unsupported Python RNA method {name:?}"))))?,
    };
    super::host::publish(run, super::host::Boundary::Rna(name, &args)).map_err(|e| thrown(&e))?;
    super::scope::enter(run, || native(args))
}

fn python_system_property(args:Vec<HostValue>)->Host {
    fn map_ids(run:&mut Run<'_>,value:&mut Value,write:bool)->Rna<()> {
        if let Some(map)=value.as_object_mut() {
            if write && map.contains_key("\0id") {return Err(ShimError::value("invalid reserved property name"));}
            if write && map.len()==1 && let Some(id)=map.get("__r").and_then(Value::as_f64) {
                let h=run.refs.record(id)?;
                if h.old()!=h.owner() || run.engine.value(h)?.field("id.us").is_none() {
                    return Err(ShimError::value("runtime property pointer requires an ID data-block"));
                }
                *value=json!({"\0id":h.old().to_string()});
            } else if !write && let Some(old)=map.get("\0id").and_then(Value::as_str).and_then(|s|s.parse().ok()) {
                *value=run.engine.script_id_from_address(old).map_or(Value::Null,|h|json!({"__r":run.refs.intern(RnaRef::Record(h))}));
            } else {
                for child in map.values_mut() {map_ids(run,child,write)?;}
            }
        } else if let Some(array)=value.as_array_mut() {
            for child in array {map_ids(run,child,write)?;}
        }
        Ok(())
    }
    step("runtime RNA property",|run|{
        let h=run.refs.record(number(&args,0)?)?;
        let name=text(&args,1)?;
        if let Some(value)=args.get(2) {
            let new=if matches!(value,HostValue::Undefined) {None} else {
                let mut data=to_json(value).map_err(|e|ShimError::value(e.message))?;
                map_ids(run,&mut data,true)?;
                Some(data)
            };
            run.engine.script_set_system_property(h,&name,new)?;
            run.touched=true;
            return Ok(HostValue::Undefined);
        }
        let Some(mut value)=run.engine.script_system_property(h,&name)? else {return Ok(HostValue::Undefined);};
        map_ids(run,&mut value,false)?;
        Ok(HostValue::from_json(&value))
    })
}

fn python_animation_clear(args:Vec<HostValue>)->Host {
    step("animation_data_clear",|run|{
        let handle=run.refs.record(number(&args,0)?)?;
        run.engine.apidata_animation_clear(handle)?;
        run.touched=true;
        Ok(HostValue::Undefined)
    })
}

fn python_items(args: Vec<HostValue>) -> Host {
    step("bpy collection", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let items = reference.items(run.engine)?;
        run.refs.reserve_records(items.len());
        Ok(HostValue::array(items.into_iter().map(|h| wrap_record(run, h))))
    })
}

pub(super) fn functions() -> HostValue {
    use super::host;
    let direct: &[(&str, Direct)] = &[
        ("cvforeach", curves_foreach),
        ("hi", host_items),
        ("cached", cached_wrapper),
        ("wrap", wrap_rna),
        ("typed", typed_wrapper),
        ("nextObject", next_object),
        ("cloneTemplate", clone_template),
        ("itemState", item_state),
        ("objectmeshcounts", mesh_edit::object_mesh_counts),
        ("graphContains", apidata::graph_contains),
        ("graphEnter", apidata::graph_enter),
        ("graphLeave", apidata::graph_leave),
        ("global", global_set),
        ("gget", global_get),
        ("gset", global_set),
        ("Vector", vector),
        ("snapshotData", snapshot_data),
        ("snapshotIteratorResult", snapshot_iterator_result),
        ("obname", object_name),
        ("obtype", object_type),
        ("obdata", object_data),
        ("obloc", object_location),
        ("obget", object_get),
        ("locx", location_component::<0>),
        ("locy", location_component::<1>),
        ("locz", location_component::<2>),
        ("obmat", object_matrix_world),
        ("key", item_named),
        ("intProperty", int_property),
        ("plainFloat", plain_float_property),
        ("items", items),
        ("idkeys", id_keys),
    ];
    let plain: &[(&str, Plain)] = &[
        ("opbegin", operator_begin),
        ("utf8val", repair_utf8),
        ("opend", operator_end),
        ("opredo_script_begin", operator_repeat_script_begin),
        ("opredo_script_end", operator_repeat_script_end),
        ("mslots", material_slots),
        ("mspop", material_slot_pop),
        ("msset", material_slot_set),
        ("basevis", object_base_state),
        ("mslink", material_slot_link),
        ("crget", color_ramp_get),
        ("nodelinksearch", studio_link_search),
        ("geometryviewer", geometry_viewer),
        ("geometryset", geometry_set),
        ("crset", color_ramp_set),
        ("cmget", curve_mapping_get),
        ("cminit", curve_mapping_init),
        ("cmset", curve_mapping_set),
        ("fnrefuse", function_refuse),
        ("seti", set_element),
        ("opcheck", operator_check),
        ("root", root),
        ("info", info),
        ("get", get),
        ("has", has),
        ("set", set),
        ("len", len),
        ("at", item_at),
        ("make", create),
        ("remove", remove),
        ("link", link),
        ("unlink", unlink),
        ("pg", idprop_get),
        ("ps", idprop_set),
        ("pdel", idprop_remove),
        ("pk", idprop_keys),
        ("sel", select_set),
        ("selget", select_get),
        ("active", active),
        ("setactive", set_active),
        ("text", text_get),
        ("settext", text_set),
        ("cwd", cwd),
        ("resolveNcase", resolve_ncase),
        ("idpropSetTyped", idprop_set_typed),
        ("idpui", idprop_ui),
        ("assetmark", mark_asset),
        ("assetclear", clear_asset),
        ("spline", legacy_spline),
        ("iddata", id_data),
        ("uid", session_uid),
        ("warn", warn),
        ("xr", xr::call),
        ("copyid", copy_id_fn),
        ("purge", orphans_purge_fn),
        ("collclear", collection_clear_fn),
        ("ntact", node_tree_active_fn),
        ("cvlen", curves_len_fn),
    ];
    let mut entries: Vec<(psychoscript::HostString, HostValue)> = direct
        .iter()
        .chain([render::DIRECT, mesh_edit::DIRECT, animation::DIRECT].into_iter().flatten())
        .copied()
        .map(|(name, f)| {
            // `new Vector(...)` makes one as `Vector(...)` does.
            let function = match name {
                // Scalar accessors publish their pending edits when switching targets.
                "hi" | "cached" | "wrap" | "typed" | "nextObject" | "cloneTemplate" | "itemState" | "Vector" | "global" | "gget" | "gset" | "meshFloatValue" | "vco"
                | "intProperty" | "plainFloat" | "obloc" | "obtype" | "obget" | "locx" | "locy" | "locz"
                | "objectmeshcounts" | "graphContains" | "graphEnter" | "graphLeave" => host::pure_direct(f),
                _ => host::direct(f),
            };
            let function = if name == "Vector" {
                function.constructible()
            } else {
                function
            };
            (name.into(), HostValue::Function(function))
        })
        .collect();
    let lanes = [
        render::PLAIN,
        modifiers::PLAIN,
        geometry::PLAIN,
        grease_pencil::PLAIN,
        mesh_edit::PLAIN,
        apimesh::PLAIN,
        animation::PLAIN,
        library::PLAIN,
        vse::PLAIN,
        particles::PLAIN,
        apidata::PLAIN,
        super::ui::PLAIN,
    ];
    entries.extend(plain.iter().chain(lanes.into_iter().flatten()).copied().map(|(name, f)| {
        (
            name.into(),
            HostValue::Function(host::rna(name, f)),
        )
    }));
    entries.push((
        "op".into(),
        HostValue::Function(host::operator()),
    ));
    entries.push((
        "hasop".into(),
        HostValue::Function(host::pure(|args, _| super::ops::has(args))),
    ));
    entries.push((
        "knownop".into(),
        HostValue::Function(host::pure(|args, _| super::ops::known(args))),
    ));
    use super::python_runtime as python;
    for (name, body) in [
        ("pyoff", python::off as Plain),
        ("pyregistered", python::registered),
        ("pyinvoke", python::invoke),
        ("pyxrstart", python::xr_start),
        ("pydraw", python::draw),
        ("pypanels", python::panels),
        ("pyaddons", python::addons),
        ("pyconsole", python::console),
    ] {
        entries.push((name.into(), HostValue::Function(host::rna(name, body))));
    }
    entries.push(("windows".into(), HostValue::Bool(cfg!(windows))));
    entries.push(("xr_supported".into(), HostValue::Bool(ba_core::dom::xr::SUPPORTED)));
    HostValue::Object(entries)
}

#[cfg(test)]
mod tests {
    #[test]
    fn host_keys_are_unique() {
        let psychoscript::HostValue::Object(entries) = super::functions() else {
            panic!("expected an RNA host object");
        };
        let mut keys = std::collections::HashSet::new();
        for (key, _) in entries {
            let key = key.to_string_lossy().into_owned();
            assert!(keys.insert(key.clone()), "duplicate RNA host key: {key}");
        }
    }
}

/// A command error from an engine failure, for a host function that reports like a command.
pub(super) fn shim_command_error(error: ShimError) -> CommandError {
    let code = error.protocol_code();
    CommandError::new(code, error.message)
}

#[allow(dead_code)]
pub(super) fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::ValidationError, message)
}
