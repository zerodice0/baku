//! `D` and `C`: the document as the program sees it. Each host function below is one step on the
//! engine (read a property, follow a pointer, list a collection, write a value); the JavaScript
//! in `bpy.js` builds bpy's objects over them. A write is checked by the engine and fails with
//! the code a program branches on (`RNA_LINKED`, `RNA_DRIVEN`, `RNA_RANGE`, `RNA_VALUE`,
//! `RNA_READ_ONLY`, `RNA_REMOVED`) before any byte of the document changes.

use super::scope::{Run, with_run};
use ba_core::dom::{BA_ERR_NOT_FOUND, Handle, Kind, RnaRef, RnaValue, ShimError};
use ba_protocol::{CommandError, ErrorCode};
use psychoscript::{Args, HostCtx, HostError, HostFunction, HostValue, Val};
use serde_json::{Value, json};

pub(super) mod apidata;
mod animation;
mod apimesh;
mod geometry;
mod grease_pencil;
mod library;
mod mesh_edit;
mod modifiers;
mod render;
pub(super) mod vse;
mod freestyle;
mod particles;

type Host = Result<HostValue, HostValue>;
type Rna<T> = Result<T, ShimError>;

/// A failed engine call as the Error the program catches, with the failure's code.
pub(super) fn thrown(error: &ShimError) -> HostValue {
    let message = if error.kind == ba_core::dom::RNA_REMOVED && !error.message.starts_with("StructRNA of type ") {
        format!(
            "StructRNA has been removed ({}): the data-block was removed or its file replaced",
            error.message
        )
    } else {
        error.message.clone()
    };
    HostValue::Error(Box::new(
        HostError::new(message).with_field("code", error.kind),
    ))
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
        f(run).map_err(|mut error| {
            if error.kind == ba_core::dom::RNA_REMOVED
                && let Some(command) = run.replaced.as_ref().and_then(|v| v["command"].as_str())
            {
                error.message.push_str(&format!("; {command} replaced the document, re-read the data-block from bpy.context or bpy.data"));
            }
            thrown(&error)
        })
    }) {
        Some(result) => result,
        None => Err(not_serving(name)),
    }
}

fn number(args: &[HostValue], index: usize) -> Rna<f64> {
    match args.get(index) {
        Some(HostValue::Number(n)) => Ok(*n),
        _ => Err(ShimError::invalid(format!(
            "expected a number as argument {}",
            index + 1
        ))),
    }
}

fn text(args: &[HostValue], index: usize) -> Rna<String> {
    match args.get(index) {
        Some(HostValue::String(s)) => Ok(s.to_string_lossy().into_owned()),
        _ => Err(ShimError::invalid(format!(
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
            _ => Err(ShimError::value("expected a data-block")),
        },
    }
}

fn record_of(run: &Run<'_>, value: Option<&HostValue>) -> Rna<Handle> {
    match reference_of(run, value)? {
        Some(RnaRef::Record(handle)) => Ok(handle),
        _ => Err(ShimError::value("expected a data-block")),
    }
}

fn number_json(n: f64) -> Value {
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

/// The name bpy gives a record's type.
fn type_name(sdna: &str) -> String {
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
        "bPoseChannel" => "PoseBone".into(),
        "DriverVar" => "DriverVariable".into(),
        "bDeformGroup" => "VertexGroup".into(),
        "TimeMarker" => "TimelineMarker".into(),
        "Tex" => "Texture".into(),
        "MetaElem" => "MetaElement".into(),
        "CameraBGImage" => "CameraBackgroundImage".into(),
        "VPaint" => "VertexPaint".into(),
        "ImagePaintSettings" => "ImagePaint".into(),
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
        "View3D" => "SpaceView3D".into(),
        "SpaceFile" => "SpaceFileBrowser".into(),
        "SpaceImage" => "SpaceImageEditor".into(),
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
        && let Some(name) = run.refs.record_names.get(h)
    {
        error.message = format!("StructRNA of type {name} has been removed");
        return error;
    }
    // The engine names the property alone for these: say what was wrong with the write.
    let reason = if error.message == key || error.message.ends_with(&format!(".{key}")) {
        match error.kind {
            ba_core::dom::RNA_RANGE => "the value is outside the property's range".to_owned(),
            ba_core::dom::RNA_READ_ONLY => "the property is read-only".to_owned(),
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
            RnaRef::Children(h, key) if matches!(key.as_str(), "freestyle_settings.linesets" | "materials" | "modifiers") =>
                Some(("parent", HostValue::Number(run.refs.intern(RnaRef::Record(*h))))),
            _ => None,
        };
        let ty = typed_name(run, &reference);
        let label = if let RnaRef::Record(h) = &reference {
            let sdna = run.engine.value(*h)?.ty();
            let label = if ty == "Modifier" { sdna.strip_suffix("Data").unwrap_or(sdna) } else { &ty };
            run.refs.record_names.insert(*h, label.to_owned());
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
            .chain(label),
        ))
    })
}

/// A property: a value, a pointer (`{__r, c}`), null, or undefined when the type has none.
fn get(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        if key == "bakes" && let RnaRef::Record(handle) = &reference
            && run.engine.value(*handle)?.ty() == "NodesModifierData"
        {
            run.engine.simzone_prepare_modifier(*handle)?;
            return Ok(HostValue::from_json(&run.engine.get_json(*handle,&key)?));
        }
        if matches!(reference, RnaRef::Data) && key == "is_dirty" {
            return Ok(HostValue::Bool(run.is_dirty()));
        }
        if let Some(value) = apidata::get(run, &reference, &key)
            .map_err(|error| at(run, &reference, &key, error))?
        {
            return Ok(value);
        }
        if matches!(reference, RnaRef::Context) && key == "mode" {
            return Ok(HostValue::from(context_mode(run)));
        }
        if let RnaRef::Record(handle) = &reference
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
            && let Some(field) = match key.as_str() {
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
                RnaRef::Record(handle) if run.engine.generated_rna_subrecord(*handle, &key)? => {
                    HostValue::from_json(&json!({"__rna_subrecord": true}))
                }
                RnaRef::Record(handle) => match described(run.engine, *handle, &key)? {
                    Some(value) => HostValue::from_json(&value),
                    None => HostValue::Undefined,
                },
                _ => HostValue::Undefined,
            }),
            Err(error) => Err(at(run, &reference, &key, error)),
        }
    })
}

/// Whether animation may reach the record: its data-block has animation data, or it is part
/// of a node tree, which holds its own.
fn may_be_animated(run: &Run<'_>, handle: Handle) -> bool {
    let Ok(value) = run.engine.value(handle) else {
        return false;
    };
    if matches!(value.ty(), "bNode" | "bNodeSocket" | "bNodeTree") {
        return true;
    }
    let owner = if value.field("id.name").is_some() {
        Some(value)
    } else {
        value.get(handle.owner())
    };
    owner.is_some_and(|owner| owner.field("adt").is_some() && owner.ptr("adt") != 0)
}

/// A property as the scene's frame has it: where an F-curve or a driver animates an element,
/// its value at the current frame, as Blender's last evaluation left it in the data-block.
/// What the program wrote since the frame last changed is still what it wrote.
fn animated(run: &Run<'_>, handle: Handle, key: &str, authored: Value) -> Value {
    let scalar = |value: &Value| matches!(value, Value::Number(_) | Value::Bool(_));
    let len = match &authored {
        Value::Array(items) if !items.is_empty() && items.iter().all(scalar) => items.len(),
        value if scalar(value) => 1,
        _ => return authored,
    };
    if !may_be_animated(run, handle) || run.held.contains(&(handle, key.to_owned(), -1)) {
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
    if may_be_animated(run, handle) {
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
    if !may_be_animated(run, handle) {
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
        reference
            .set(run.engine, &key, value)
            .map_err(|error| at(run, &reference, &key, error))?;
        run.touched = true;
        if let RnaRef::Record(handle) = &reference {
            hold(run, *handle, &key, -1);
        }
        Ok(HostValue::Undefined)
    })
}

fn len(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        Ok(HostValue::Number(reference.items(run.engine)?.len() as f64))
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

/// The item of a name, or -1.
fn item_named(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let name = text(&args, 1)?;
        let found = match &reference {
            RnaRef::Children(owner, key) => match (run.engine.value(*owner)?.ty(), key.as_str()) {
                ("Object", "modifiers") => modifiers::item_named(run, *owner, &name)?,
                ("FCurve" | "NlaStrip", "modifiers") => animation::item_named(run, *owner, key, &name)?,
                ("LayerCollection", "children") => render::item_named(run, *owner, key, &name)?,
                ("bNode", "inputs" | "outputs") => match reference.named(run.engine, &name)? {
                    Some(socket) => Some(socket),
                    None => reference.items(run.engine)?.into_iter().find(|&socket| {
                        run.engine.value(socket).is_ok_and(|v| {
                            v.string("name") == name || v.string("identifier") == name
                        })
                    }),
                },
                _ => reference.named(run.engine, &name)?,
            },
            _ => reference.named(run.engine, &name)?,
        };
        Ok(match found {
            Some(handle) => wrap_record(run, handle),
            None => HostValue::Number(-1.),
        })
    })
}

fn items(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let handles = reference.items(run.engine)?;
        Ok(HostValue::array(
            handles.into_iter().map(|handle| wrap_record(run, handle)),
        ))
    })
}

/// The node of a tree that owns a socket, and whether the socket is one of its outputs.
fn socket_node(run: &Run<'_>, tree: Handle, socket: Handle) -> Rna<(Handle, bool)> {
    for node in run.engine.nodes(tree)? {
        if run.engine.outputs(node)?.contains(&socket) {
            return Ok((node, true));
        }
        if run.engine.inputs(node)?.contains(&socket) {
            return Ok((node, false));
        }
    }
    Err(ShimError::value("the socket is not in this node tree"))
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
                return Err(ShimError::unsupported(
                    "libraries are made by D.libraries.load(path, {...})",
                ));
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
                if args
                    .iter()
                    .skip(5)
                    .any(|arg| !matches!(arg, HostValue::Undefined))
                {
                    return Err(ShimError::unsupported(
                        "D.images.new(name, width, height, options): too many arguments",
                    ));
                }
                let mut alpha = false;
                let mut float_buffer = false;
                let mut color = [0.0_f32, 0.0, 0.0, 1.0];
                let mut is_data = false;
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
                        return Err(ShimError::unsupported(
                            "D.images.new(name, width, height, options): options must be an object",
                        ));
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
                    let (idname, name) = match args.get(1) {
                        Some(options @ HostValue::Object(_)) => {
                            let idname = options.get("type").and_then(HostValue::as_str)
                                .ok_or_else(|| ShimError::value("Nodes.new(type): type must be a string"))?;
                            (idname.to_owned(), default_node_name(idname))
                        }
                        _ => {
                            let idname = text(&args, 1)?;
                            let name = optional_text(&args, 2)
                                .unwrap_or_else(|| default_node_name(&idname));
                            (idname, name)
                        }
                    };
                    run.engine.transaction(|engine| {
                        let node = engine.create_node(*owner, &idname, &name)?;
                        populate_default_node_sockets(engine, *owner, node, &idname)?;
                        Ok(node)
                    })?
                }
                "links" => {
                    let a = record_of(run, args.get(1))?;
                    let b = record_of(run, args.get(2))?;
                    let (a_node, a_out) = socket_node(run, *owner, a)?;
                    let (b_node, b_out) = socket_node(run, *owner, b)?;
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
                    run.engine.create_link(*owner, from.0, from.1, to.0, to.1)?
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
                let value = if may_be_animated(run, handle) {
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
        let owner = handle.owner();
        if run.engine.value(handle)?.field("id.name").is_some() {
            return Ok(wrap_record(run, handle));
        }
        let found = [
            Kind::Object,
            Kind::Mesh,
            Kind::Material,
            Kind::Scene,
            Kind::Collection,
            Kind::Camera,
            Kind::Light,
            Kind::Armature,
            Kind::Action,
            Kind::World,
            Kind::Image,
            Kind::ShaderNodeTree,
            Kind::Text,
            Kind::Font,
            Kind::Volume,
            Kind::Curves,
            Kind::ShapeKey,
            Kind::Library,
        ]
        .into_iter()
        .flat_map(|kind| run.engine.items(kind))
        .find(|id| id.old() == owner);
        Ok(match found {
            Some(id) => wrap_record(run, id),
            None => HostValue::Null,
        })
    })
}

/// `id.session_uid`: a number that names the data-block for as long as the file is open.
fn session_uid(args: Vec<HostValue>) -> Host {
    step("D", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        run.engine.value(handle)?;
        Ok(HostValue::Number(handle.session_uid() as f64))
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
        run.engine.value(handle)?;
        let on = matches!(args.get(1), Some(HostValue::Bool(true)));
        let mut selected = run.engine.selected_objects()?;
        selected.retain(|other| *other != handle);
        if on {
            selected.push(handle);
        }
        let active = run.engine.active_object();
        run.engine.select(&selected, active)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn select_get(args: Vec<HostValue>) -> Host {
    step("select_get", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        run.engine.value(handle)?;
        Ok(HostValue::Bool(
            run.engine.selected_objects()?.contains(&handle),
        ))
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
        let selected = run.engine.selected_objects()?;
        run.touched = true;
        run.engine.select(&selected, target)?;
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
fn plural(kind: Kind) -> Option<&'static str> {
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
fn operator_begin(_args: Vec<HostValue>) -> Host {
    step("bpy.ops", |run| {
        if run.operators.len() >= 16 {
            return Err(ShimError::unsupported(
                "bpy.ops: operators call each other more than 16 deep",
            ));
        }
        run.operators.push(run.engine.checkpoint());
        Ok(HostValue::Undefined)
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
        }
        Ok(HostValue::Undefined)
    });
    outcome.unwrap_or_else(|| Err(not_serving("bpy.ops")))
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
    let make = cx.get(rna, "makeVector")?;
    let values: Vec<_> = (0..args.len()).map(|i| args.get(i)).collect();
    cx.call(make, Val::undefined(), &values)
}

fn default_node_name(idname: &str) -> String {
    if let Some(name) = geometry::name(idname).or_else(|| render::name(idname)) {
        return name.into();
    }
    match idname {
        "NodeGroupInput" => "Group Input".into(),
        "NodeGroupOutput" => "Group Output".into(),
        "ShaderNodeTexImage" => "Image Texture".into(),
        "ShaderNodeBsdfPrincipled" => "Principled BSDF".into(),
        "ShaderNodeBsdfRefraction" => "Refraction BSDF".into(),
        "ShaderNodeBsdfAnisotropic" | "ShaderNodeBsdfGlossy" => "Glossy BSDF".into(),
        "ShaderNodeBsdfTranslucent" => "Translucent BSDF".into(),
        "ShaderNodeCameraData" => "Camera Data".into(),
        "ShaderNodeNewGeometry" => "Geometry".into(),
        "ShaderNodeMapRange" => "Map Range".into(),
        "ShaderNodeOutputMaterial" => "Material Output".into(),
        "ShaderNodeOutputWorld" => "World Output".into(),
        "ShaderNodeBackground" => "Background".into(),
        "ShaderNodeEmission" => "Emission".into(),
        "ShaderNodeNormalMap" => "Normal Map".into(),
        "ShaderNodeBump" => "Bump".into(),
        "ShaderNodeMapping" => "Mapping".into(),
        "ShaderNodeTexCoord" => "Texture Coordinate".into(),
        "ShaderNodeCombineXYZ" => "Combine XYZ".into(),
        "ShaderNodeSeparateXYZ" => "Separate XYZ".into(),
        "ShaderNodeMath" => "Math".into(),
        "ShaderNodeVectorMath" => "Vector Math".into(),
        "ShaderNodeValue" => "Value".into(),
        _ => idname.into(),
    }
}

fn input_float(
    engine: &mut ba_core::dom::NativeEngine,
    node: Handle,
    idname: &str,
    name: &str,
    value: f32,
    range: Option<(f32, f32)>,
) -> Rna<()> {
    let socket = engine.create_input_socket(node, idname, name, name)?;
    engine.set_socket_float(socket, value)?;
    let range = range.or_else(|| (idname == "NodeSocketFloatFactor").then_some((0.0, 1.0)));
    if let Some((min, max)) = range {
        engine.set_socket_float_range(socket, Some(min), Some(max))?;
    }
    Ok(())
}

fn input_color(
    engine: &mut ba_core::dom::NativeEngine,
    node: Handle,
    name: &str,
    value: [f32; 4],
) -> Rna<()> {
    let socket = engine.create_input_socket(node, "NodeSocketColor", name, name)?;
    engine.set_socket_color(socket, value)?;
    Ok(())
}

fn input_vector(
    engine: &mut ba_core::dom::NativeEngine,
    node: Handle,
    identifier: &str,
    name: &str,
    value: [f32; 3],
) -> Rna<()> {
    let socket = engine.create_input_socket(node, "NodeSocketVector", identifier, name)?;
    if value != [0.0, 0.0, 0.0] {
        engine.set_socket_vector(socket, value)?;
    }
    Ok(())
}

fn input_bool(
    engine: &mut ba_core::dom::NativeEngine,
    node: Handle,
    name: &str,
    value: bool,
) -> Rna<()> {
    let socket = engine.create_input_socket(node, "NodeSocketBool", name, name)?;
    engine.set_socket_bool(socket, value)?;
    Ok(())
}

fn mix_rgb_sockets(
    engine: &mut ba_core::dom::NativeEngine,
    node: Handle,
    output: &str,
) -> Rna<()> {
    let f = engine.create_input_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
    engine.set_socket_float(f, 0.5)?;
    let c1 = engine.create_input_socket(node, "NodeSocketColor", "Color1", "Color1")?;
    engine.set_socket_color(c1, [0.5, 0.5, 0.5, 1.0])?;
    let c2 = engine.create_input_socket(node, "NodeSocketColor", "Color2", "Color2")?;
    engine.set_socket_color(c2, [0.5, 0.5, 0.5, 1.0])?;
    engine.create_output_socket(node, "NodeSocketColor", output, output)?;
    Ok(())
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
    match idname {
        "NodeGroupOutput" => {
            for (identifier, name, stype, _, is_out) in engine.tree_interface_sockets(tree)? {
                if is_out {
                    engine.create_socket(node, true, &stype, &identifier, &name)?;
                }
            }
        }
        "NodeGroupInput" => {
            for (identifier, name, stype, _, is_out) in engine.tree_interface_sockets(tree)? {
                if !is_out {
                    engine.create_socket(node, false, &stype, &identifier, &name)?;
                }
            }
        }
        "ShaderNodeTexImage" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Alpha", "Alpha")?;
            engine.set_node_storage(
                node,
                "NodeTexImage",
                &[
                    ba_core::dom::StorageField::Floats("base.tex_mapping.size", &[1.0, 1.0, 1.0]),
                    ba_core::dom::StorageField::Floats("base.tex_mapping.max", &[1.0, 1.0, 1.0]),
                    ba_core::dom::StorageField::Int("base.tex_mapping.projx", 1),
                    ba_core::dom::StorageField::Int("base.tex_mapping.projy", 2),
                    ba_core::dom::StorageField::Int("base.tex_mapping.projz", 3),
                    ba_core::dom::StorageField::Int("iuser.frames", 1),
                    ba_core::dom::StorageField::Int("iuser.sfra", 1),
                ],
            )?;
        }
        "ShaderNodeTexEnvironment" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_node_storage(
                node,
                "NodeTexEnvironment",
                &[
                    ba_core::dom::StorageField::Floats("base.tex_mapping.size", &[1.0, 1.0, 1.0]),
                    ba_core::dom::StorageField::Floats("base.tex_mapping.max", &[1.0, 1.0, 1.0]),
                    ba_core::dom::StorageField::Int("base.tex_mapping.projx", 1),
                    ba_core::dom::StorageField::Int("base.tex_mapping.projy", 2),
                    ba_core::dom::StorageField::Int("base.tex_mapping.projz", 3),
                    ba_core::dom::StorageField::Int("iuser.frames", 1),
                    ba_core::dom::StorageField::Int("iuser.sfra", 1),
                ],
            )?;
        }
        "ShaderNodeTexCoord" => {
            for out in [
                "Generated",
                "Normal",
                "UV",
                "Object",
                "Camera",
                "Window",
                "Reflection",
            ] {
                engine.create_output_socket(node, "NodeSocketVector", out, out)?;
            }
        }
        "ShaderNodeUVMap" => {
            engine.create_output_socket(node, "NodeSocketVector", "UV", "UV")?;
            engine.set_node_storage(node, "NodeShaderUVMap", &[])?;
        }
        "ShaderNodeMapping" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_input_socket(node, "NodeSocketVector", "Location", "Location")?;
            engine.create_input_socket(node, "NodeSocketVector", "Rotation", "Rotation")?;
            let sc = engine.create_input_socket(node, "NodeSocketVector", "Scale", "Scale")?;
            engine.set_socket_vector(sc, [1.0, 1.0, 1.0])?;
            engine.create_output_socket(node, "NodeSocketVector", "Vector", "Vector")?;
        }
        "ShaderNodeAttribute" => {
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Alpha", "Alpha")?;
            engine.set_node_storage(node, "NodeShaderAttribute", &[])?;
        }
        "ShaderNodeVertexColor" => {
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Alpha", "Alpha")?;
            engine.set_node_storage(node, "NodeShaderVertexColor", &[])?;
        }
        "ShaderNodeNormalMap" => {
            let st = engine.create_input_socket(node, "NodeSocketFloat", "Strength", "Strength")?;
            engine.set_socket_float(st, 1.0)?;
            let col = engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(col, [0.5, 0.5, 1.0, 1.0])?;
            engine.create_output_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            engine.set_node_storage(node, "NodeShaderNormalMap", &[])?;
        }
        "ShaderNodeBump" => {
            let st = engine.create_input_socket(node, "NodeSocketFloat", "Strength", "Strength")?;
            engine.set_socket_float(st, 1.0)?;
            let dist =
                engine.create_input_socket(node, "NodeSocketFloat", "Distance", "Distance")?;
            engine.set_socket_float(dist, 1.0)?;
            let flt = engine.create_input_socket(
                node,
                "NodeSocketFloat",
                "Filter Width",
                "Filter Width",
            )?;
            engine.set_socket_float(flt, 0.1)?;
            engine.create_input_socket(node, "NodeSocketFloat", "Height", "Height")?;
            engine.create_input_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            engine.create_output_socket(node, "NodeSocketVector", "Normal", "Normal")?;
        }
        "ShaderNodeDisplacement" => {
            engine.create_input_socket(node, "NodeSocketFloat", "Height", "Height")?;
            let mid =
                engine.create_input_socket(node, "NodeSocketFloat", "Midlevel", "Midlevel")?;
            engine.set_socket_float(mid, 0.5)?;
            let sc = engine.create_input_socket(node, "NodeSocketFloat", "Scale", "Scale")?;
            engine.set_socket_float(sc, 1.0)?;
            engine.create_input_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            engine.create_output_socket(
                node,
                "NodeSocketVector",
                "Displacement",
                "Displacement",
            )?;
        }
        "ShaderNodeVectorDisplacement" => {
            engine.create_input_socket(node, "NodeSocketColor", "Vector", "Vector")?;
            engine.create_input_socket(node, "NodeSocketFloat", "Midlevel", "Midlevel")?;
            let sc = engine.create_input_socket(node, "NodeSocketFloat", "Scale", "Scale")?;
            engine.set_socket_float(sc, 1.0)?;
            engine.create_output_socket(
                node,
                "NodeSocketVector",
                "Displacement",
                "Displacement",
            )?;
        }
        "ShaderNodeVolumePrincipled" => {
            let col = engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(col, [0.5, 0.5, 0.5, 1.0])?;
            engine.create_input_socket(
                node,
                "NodeSocketString",
                "Color Attribute",
                "Color Attribute",
            )?;
            let den = engine.create_input_socket(node, "NodeSocketFloat", "Density", "Density")?;
            engine.set_socket_float(den, 1.0)?;
            let da = engine.create_input_socket(
                node,
                "NodeSocketString",
                "Density Attribute",
                "Density Attribute",
            )?;
            engine.set_socket_string(da, "density")?;
            engine.create_input_socket(node, "NodeSocketFloat", "Anisotropy", "Anisotropy")?;
            engine.create_input_socket(
                node,
                "NodeSocketColor",
                "Absorption Color",
                "Absorption Color",
            )?;
            engine.create_input_socket(
                node,
                "NodeSocketFloat",
                "Emission Strength",
                "Emission Strength",
            )?;
            let ec = engine.create_input_socket(
                node,
                "NodeSocketColor",
                "Emission Color",
                "Emission Color",
            )?;
            engine.set_socket_color(ec, [1.0, 1.0, 1.0, 1.0])?;
            engine.create_input_socket(
                node,
                "NodeSocketFloat",
                "Blackbody Intensity",
                "Blackbody Intensity",
            )?;
            let bt = engine.create_input_socket(
                node,
                "NodeSocketColor",
                "Blackbody Tint",
                "Blackbody Tint",
            )?;
            engine.set_socket_color(bt, [1.0, 1.0, 1.0, 1.0])?;
            let temp = engine.create_input_socket(
                node,
                "NodeSocketFloat",
                "Temperature",
                "Temperature",
            )?;
            engine.set_socket_float(temp, 1000.0)?;
            let ta = engine.create_input_socket(
                node,
                "NodeSocketString",
                "Temperature Attribute",
                "Temperature Attribute",
            )?;
            engine.set_socket_string(ta, "temperature")?;
            engine.create_output_socket(node, "NodeSocketShader", "Volume", "Volume")?;
        }
        "ShaderNodeVolumeScatter" | "ShaderNodeVolumeAbsorption" => {
            let col = engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(col, [0.8, 0.8, 0.8, 1.0])?;
            let den = engine.create_input_socket(node, "NodeSocketFloat", "Density", "Density")?;
            engine.set_socket_float(den, 1.0)?;
            if idname == "ShaderNodeVolumeScatter" {
                engine.create_input_socket(node, "NodeSocketFloat", "Anisotropy", "Anisotropy")?;
            }
            engine.create_output_socket(node, "NodeSocketShader", "Volume", "Volume")?;
        }
        "ShaderNodeBsdfPrincipled" => {
            input_color(engine, node, "Base Color", [0.8, 0.8, 0.8, 1.0])?;
            input_float(engine, node, "NodeSocketFloatFactor", "Metallic", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloatFactor", "Roughness", 0.5, None)?;
            input_float(
                engine,
                node,
                "NodeSocketFloat",
                "IOR",
                1.5,
                Some((0.0, 1000.0)),
            )?;
            input_float(engine, node, "NodeSocketFloatFactor", "Alpha", 1.0, None)?;
            input_bool(engine, node, "Thin Wall", false)?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Diffuse Roughness",
                0.0,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Subsurface Weight",
                0.0,
                None,
            )?;
            input_vector(
                engine,
                node,
                "Subsurface Radius",
                "Subsurface Radius",
                [1.0, 0.2, 0.1],
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatDistance",
                "Subsurface Scale",
                0.005,
                Some((0.0, f32::MAX)),
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Subsurface IOR",
                1.4,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Subsurface Anisotropy",
                0.0,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Specular IOR Level",
                0.5,
                None,
            )?;
            input_color(engine, node, "Specular Tint", [1.0, 1.0, 1.0, 1.0])?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Anisotropic",
                0.0,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Anisotropic Rotation",
                0.0,
                None,
            )?;
            input_vector(engine, node, "Tangent", "Tangent", [0.0, 0.0, 0.0])?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Transmission Weight",
                0.0,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Transmission Dispersion Scale",
                0.0,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloat",
                "Transmission Dispersion Abbe Number",
                20.0,
                Some((0.0, f32::MAX)),
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Coat Weight",
                0.0,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Coat Roughness",
                0.03,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloat",
                "Coat IOR",
                1.5,
                Some((0.0, 1000.0)),
            )?;
            input_color(engine, node, "Coat Tint", [1.0, 1.0, 1.0, 1.0])?;
            input_vector(engine, node, "Coat Normal", "Coat Normal", [0.0, 0.0, 0.0])?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Sheen Weight",
                0.0,
                None,
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Sheen Roughness",
                0.5,
                None,
            )?;
            input_color(engine, node, "Sheen Tint", [1.0, 1.0, 1.0, 1.0])?;
            input_color(engine, node, "Emission Color", [1.0, 1.0, 1.0, 1.0])?;
            input_float(engine, node, "NodeSocketFloat", "Emission Strength", 0.0, None)?;
            input_float(
                engine,
                node,
                "NodeSocketFloatWavelength",
                "Thin Film Thickness",
                0.0,
                Some((0.0, f32::MAX)),
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloat",
                "Thin Film IOR",
                1.33,
                Some((0.0, 1000.0)),
            )?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfRefraction" => {
            input_color(engine, node, "Color", [1.0, 1.0, 1.0, 1.0])?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Roughness",
                0.0,
                Some((0.0, 1.0)),
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloat",
                "IOR",
                1.45,
                Some((0.0, 1000.0)),
            )?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfAnisotropic" | "ShaderNodeBsdfGlossy" => {
            input_color(engine, node, "Color", [0.8, 0.8, 0.8, 1.0])?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Roughness",
                0.5,
                Some((0.0, 1.0)),
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloat",
                "Anisotropy",
                0.0,
                Some((-0.99, 0.99)),
            )?;
            input_float(
                engine,
                node,
                "NodeSocketFloatFactor",
                "Rotation",
                0.0,
                None,
            )?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            input_vector(engine, node, "Tangent", "Tangent", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfTranslucent" => {
            input_color(engine, node, "Color", [0.8, 0.8, 0.8, 1.0])?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeCameraData" => {
            engine.create_output_socket(node, "NodeSocketVector", "View Vector", "View Vector")?;
            engine.create_output_socket(node, "NodeSocketFloat", "View Z Depth", "View Z Depth")?;
            engine.create_output_socket(
                node,
                "NodeSocketFloat",
                "View Distance",
                "View Distance",
            )?;
        }
        "ShaderNodeNewGeometry" => {
            for out in [
                "Position",
                "Normal",
                "Tangent",
                "True Normal",
                "Incoming",
                "Parametric",
            ] {
                engine.create_output_socket(node, "NodeSocketVector", out, out)?;
            }
            for out in ["Backfacing", "Pointiness", "Random Per Island"] {
                engine.create_output_socket(node, "NodeSocketFloat", out, out)?;
            }
        }
        "ShaderNodeMapRange" => {
            input_float(engine, node, "NodeSocketFloat", "Value", 1.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "From Min", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "From Max", 1.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "To Min", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "To Max", 1.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Steps", 4.0, None)?;
            input_vector(engine, node, "Vector", "Vector", [0.0, 0.0, 0.0])?;
            input_vector(
                engine,
                node,
                "From_Min_FLOAT3",
                "From Min",
                [0.0, 0.0, 0.0],
            )?;
            input_vector(
                engine,
                node,
                "From_Max_FLOAT3",
                "From Max",
                [1.0, 1.0, 1.0],
            )?;
            input_vector(engine, node, "To_Min_FLOAT3", "To Min", [0.0, 0.0, 0.0])?;
            input_vector(engine, node, "To_Max_FLOAT3", "To Max", [1.0, 1.0, 1.0])?;
            input_vector(engine, node, "Steps_FLOAT3", "Steps", [4.0, 4.0, 4.0])?;
            engine.create_output_socket(node, "NodeSocketFloat", "Result", "Result")?;
            engine.create_output_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            if engine.document().dna().find("NodeMapRange").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeMapRange",
                    &[
                        ba_core::dom::StorageField::Int("data_type", 10),
                        ba_core::dom::StorageField::Int("interpolation_type", 0),
                        ba_core::dom::StorageField::Int("clamp", 1),
                    ],
                )?;
            }
        }
        "ShaderNodeBsdfDiffuse" => {
            let c = engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(c, [0.8, 0.8, 0.8, 1.0])?;
            engine.create_input_socket(node, "NodeSocketFloat", "Roughness", "Roughness")?;
            engine.create_input_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfGlass" => {
            let c = engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(c, [1.0, 1.0, 1.0, 1.0])?;
            engine.create_input_socket(node, "NodeSocketFloat", "Roughness", "Roughness")?;
            let ior = engine.create_input_socket(node, "NodeSocketFloat", "IOR", "IOR")?;
            engine.set_socket_float(ior, 1.45)?;
            engine.create_input_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfTransparent" => {
            let c = engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(c, [1.0, 1.0, 1.0, 1.0])?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeMixShader" => {
            let f = engine.create_input_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            engine.set_socket_float(f, 0.5)?;
            engine.create_input_socket(node, "NodeSocketShader", "Shader", "Shader")?;
            engine.create_input_socket(node, "NodeSocketShader", "Shader_001", "Shader")?;
            engine.create_output_socket(node, "NodeSocketShader", "Shader", "Shader")?;
        }
        "ShaderNodeAddShader" => {
            engine.create_input_socket(node, "NodeSocketShader", "Shader", "Shader")?;
            engine.create_input_socket(node, "NodeSocketShader", "Shader_001", "Shader")?;
            engine.create_output_socket(node, "NodeSocketShader", "Shader", "Shader")?;
        }
        "ShaderNodeMath" => {
            let a = engine.create_input_socket(node, "NodeSocketFloat", "Value", "Value")?;
            engine.set_socket_float(a, 0.5)?;
            let b = engine.create_input_socket(node, "NodeSocketFloat", "Value_001", "Value")?;
            engine.set_socket_float(b, 0.5)?;
            let c = engine.create_input_socket(node, "NodeSocketFloat", "Value_002", "Value")?;
            engine.set_socket_float(c, 0.5)?;
            engine.create_output_socket(node, "NodeSocketFloat", "Value", "Value")?;
        }
        "ShaderNodeVectorMath" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_input_socket(node, "NodeSocketVector", "Vector_001", "Vector")?;
            engine.create_input_socket(node, "NodeSocketVector", "Vector_002", "Vector")?;
            let sc = engine.create_input_socket(node, "NodeSocketFloat", "Scale", "Scale")?;
            engine.set_socket_float(sc, 1.0)?;
            engine.create_output_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Value", "Value")?;
        }
        "ShaderNodeMix" => {
            let f =
                engine.create_input_socket(node, "NodeSocketFloat", "Factor_Float", "Factor")?;
            engine.set_socket_float(f, 0.5)?;
            let fv =
                engine.create_input_socket(node, "NodeSocketVector", "Factor_Vector", "Factor")?;
            engine.set_socket_vector(fv, [0.5, 0.5, 0.5])?;
            engine.create_input_socket(node, "NodeSocketFloat", "A_Float", "A")?;
            engine.create_input_socket(node, "NodeSocketFloat", "B_Float", "B")?;
            engine.create_input_socket(node, "NodeSocketVector", "A_Vector", "A")?;
            engine.create_input_socket(node, "NodeSocketVector", "B_Vector", "B")?;
            let ca = engine.create_input_socket(node, "NodeSocketColor", "A_Color", "A")?;
            engine.set_socket_color(ca, [0.5, 0.5, 0.5, 1.0])?;
            let cb = engine.create_input_socket(node, "NodeSocketColor", "B_Color", "B")?;
            engine.set_socket_color(cb, [0.5, 0.5, 0.5, 1.0])?;
            engine.create_input_socket(node, "NodeSocketRotation", "A_Rotation", "A")?;
            engine.create_input_socket(node, "NodeSocketRotation", "B_Rotation", "B")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Result_Float", "Result")?;
            engine.create_output_socket(node, "NodeSocketVector", "Result_Vector", "Result")?;
            engine.create_output_socket(node, "NodeSocketColor", "Result_Color", "Result")?;
            engine.create_output_socket(
                node,
                "NodeSocketRotation",
                "Result_Rotation",
                "Result",
            )?;
            if engine.document().dna().find("NodeShaderMix").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeShaderMix",
                    &[
                        ba_core::dom::StorageField::Int("data_type", 0),
                        ba_core::dom::StorageField::Int("factor_mode", 0),
                        ba_core::dom::StorageField::Int("clamp_factor", 1),
                        ba_core::dom::StorageField::Int("clamp_result", 0),
                        ba_core::dom::StorageField::Int("blend_type", 0),
                    ],
                )?;
            }
            engine.sync_shader_mix_sockets(node)?;
        }
        "ShaderNodeMixRGB" => mix_rgb_sockets(engine, node, "Color")?,
        "ShaderNodeRGB" => {
            let out = engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(out, [0.5, 0.5, 0.5, 1.0])?;
        }
        "ShaderNodeValToRGB" => {
            let f = engine.create_input_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            engine.set_socket_float(f, 0.5)?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Alpha", "Alpha")?;
            let _ = engine.set_color_ramp(
                node,
                "LINEAR",
                &[(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])],
            );
        }
        "ShaderNodeTexNoise" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_input_socket(node, "NodeSocketFloat", "W", "W")?;
            let sc = engine.create_input_socket(node, "NodeSocketFloat", "Scale", "Scale")?;
            engine.set_socket_float(sc, 5.0)?;
            let dt = engine.create_input_socket(node, "NodeSocketFloat", "Detail", "Detail")?;
            engine.set_socket_float(dt, 2.0)?;
            let rg =
                engine.create_input_socket(node, "NodeSocketFloat", "Roughness", "Roughness")?;
            engine.set_socket_float(rg, 0.5)?;
            let lc =
                engine.create_input_socket(node, "NodeSocketFloat", "Lacunarity", "Lacunarity")?;
            engine.set_socket_float(lc, 2.0)?;
            engine.create_input_socket(node, "NodeSocketFloat", "Offset", "Offset")?;
            let gn = engine.create_input_socket(node, "NodeSocketFloat", "Gain", "Gain")?;
            engine.set_socket_float(gn, 1.0)?;
            engine.create_input_socket(node, "NodeSocketFloat", "Distortion", "Distortion")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            if engine.document().dna().find("NodeTexNoise").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeTexNoise",
                    &[
                        ba_core::dom::StorageField::Int("dimensions", 3),
                        ba_core::dom::StorageField::Int("type", 1),
                        ba_core::dom::StorageField::Int("normalize", 1),
                    ],
                )?;
            }
        }
        "ShaderNodeTexChecker" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            let c1 = engine.create_input_socket(node, "NodeSocketColor", "Color1", "Color1")?;
            engine.set_socket_color(c1, [0.8, 0.8, 0.8, 1.0])?;
            let c2 = engine.create_input_socket(node, "NodeSocketColor", "Color2", "Color2")?;
            engine.set_socket_color(c2, [0.2, 0.2, 0.2, 1.0])?;
            let sc = engine.create_input_socket(node, "NodeSocketFloat", "Scale", "Scale")?;
            engine.set_socket_float(sc, 5.0)?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
        }
        "ShaderNodeTexVoronoi" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_input_socket(node, "NodeSocketFloat", "W", "W")?;
            let sc = engine.create_input_socket(node, "NodeSocketFloat", "Scale", "Scale")?;
            engine.set_socket_float(sc, 5.0)?;
            engine.create_input_socket(node, "NodeSocketFloat", "Detail", "Detail")?;
            let rg =
                engine.create_input_socket(node, "NodeSocketFloat", "Roughness", "Roughness")?;
            engine.set_socket_float(rg, 0.5)?;
            let lc =
                engine.create_input_socket(node, "NodeSocketFloat", "Lacunarity", "Lacunarity")?;
            engine.set_socket_float(lc, 2.0)?;
            let sm =
                engine.create_input_socket(node, "NodeSocketFloat", "Smoothness", "Smoothness")?;
            engine.set_socket_float(sm, 1.0)?;
            let ex =
                engine.create_input_socket(node, "NodeSocketFloat", "Exponent", "Exponent")?;
            engine.set_socket_float(ex, 0.5)?;
            let rd =
                engine.create_input_socket(node, "NodeSocketFloat", "Randomness", "Randomness")?;
            engine.set_socket_float(rd, 1.0)?;
            engine.create_output_socket(node, "NodeSocketFloat", "Distance", "Distance")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketVector", "Position", "Position")?;
            engine.create_output_socket(node, "NodeSocketFloat", "W", "W")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Radius", "Radius")?;
            if engine.document().dna().find("NodeTexVoronoi").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeTexVoronoi",
                    &[
                        ba_core::dom::StorageField::Int("dimensions", 3),
                        ba_core::dom::StorageField::Int("feature", 0),
                        ba_core::dom::StorageField::Int("distance", 0),
                        ba_core::dom::StorageField::Int("normalize", 0),
                    ],
                )?;
            }
        }
        "ShaderNodeTexWave" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            let sc = engine.create_input_socket(node, "NodeSocketFloat", "Scale", "Scale")?;
            engine.set_socket_float(sc, 5.0)?;
            engine.create_input_socket(node, "NodeSocketFloat", "Distortion", "Distortion")?;
            let dt = engine.create_input_socket(node, "NodeSocketFloat", "Detail", "Detail")?;
            engine.set_socket_float(dt, 2.0)?;
            let ds = engine.create_input_socket(
                node,
                "NodeSocketFloat",
                "Detail Scale",
                "Detail Scale",
            )?;
            engine.set_socket_float(ds, 1.0)?;
            let dr = engine.create_input_socket(
                node,
                "NodeSocketFloat",
                "Detail Roughness",
                "Detail Roughness",
            )?;
            engine.set_socket_float(dr, 0.5)?;
            engine.create_input_socket(node, "NodeSocketFloat", "Phase Offset", "Phase Offset")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            if engine.document().dna().find("NodeTexWave").is_some() {
                engine.set_node_storage(node, "NodeTexWave", &[])?;
            }
        }
        "ShaderNodeTexGradient" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            if engine.document().dna().find("NodeTexGradient").is_some() {
                engine.set_node_storage(node, "NodeTexGradient", &[])?;
            }
        }
        "ShaderNodeTexSky" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            if engine.document().dna().find("NodeTexSky").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeTexSky",
                    &[
                        ba_core::dom::StorageField::Int("sky_model", 2),
                        ba_core::dom::StorageField::Int("sun_disc", 1),
                        ba_core::dom::StorageField::Floats("sun_direction", &[0.0, 0.0, 1.0]),
                        ba_core::dom::StorageField::Floats("turbidity", &[2.2]),
                        ba_core::dom::StorageField::Floats("ground_albedo", &[0.3]),
                        ba_core::dom::StorageField::Floats("sun_size", &[0.009512]),
                        ba_core::dom::StorageField::Floats("sun_intensity", &[1.0]),
                        ba_core::dom::StorageField::Floats("sun_elevation", &[0.261799]),
                        ba_core::dom::StorageField::Floats("air_density", &[1.0]),
                        ba_core::dom::StorageField::Floats("dust_density", &[1.0]),
                        ba_core::dom::StorageField::Floats("ozone_density", &[1.0]),
                    ],
                )?;
            }
        }
        "ShaderNodeAmbientOcclusion" => {
            let c = engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(c, [1.0, 1.0, 1.0, 1.0])?;
            let d = engine.create_input_socket(node, "NodeSocketFloat", "Distance", "Distance")?;
            engine.set_socket_float(d, 1.0)?;
            engine.create_input_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "AO", "AO")?;
        }
        "ShaderNodeLightPath" => {
            for out in [
                "Is Camera Ray",
                "Is Shadow Ray",
                "Is Diffuse Ray",
                "Is Glossy Ray",
                "Is Singular Ray",
                "Is Reflection Ray",
                "Is Transmission Ray",
                "Ray Length",
                "Ray Depth",
                "Diffuse Depth",
                "Glossy Depth",
                "Transparent Depth",
                "Transmission Depth",
            ] {
                engine.create_output_socket(node, "NodeSocketFloat", out, out)?;
            }
        }
        "ShaderNodeObjectInfo" => {
            engine.create_output_socket(node, "NodeSocketVector", "Location", "Location")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Alpha", "Alpha")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Object Index", "Object Index")?;
            engine.create_output_socket(
                node,
                "NodeSocketFloat",
                "Material Index",
                "Material Index",
            )?;
            engine.create_output_socket(node, "NodeSocketFloat", "Random", "Random")?;
        }
        "ShaderNodeFresnel" => {
            let ior = engine.create_input_socket(node, "NodeSocketFloat", "IOR", "IOR")?;
            engine.set_socket_float(ior, 1.5)?;
            engine.create_input_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
        }
        "ShaderNodeLayerWeight" => {
            let bl = engine.create_input_socket(node, "NodeSocketFloat", "Blend", "Blend")?;
            engine.set_socket_float(bl, 0.5)?;
            engine.create_input_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fresnel", "Fresnel")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Facing", "Facing")?;
        }
        "ShaderNodeHueSaturation" => {
            let h = engine.create_input_socket(node, "NodeSocketFloat", "Hue", "Hue")?;
            engine.set_socket_float(h, 0.5)?;
            let s =
                engine.create_input_socket(node, "NodeSocketFloat", "Saturation", "Saturation")?;
            engine.set_socket_float(s, 1.0)?;
            let v = engine.create_input_socket(node, "NodeSocketFloat", "Value", "Value")?;
            engine.set_socket_float(v, 1.0)?;
            let f = engine.create_input_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            engine.set_socket_float(f, 1.0)?;
            engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
        }
        "ShaderNodeBrightContrast" => {
            engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_input_socket(node, "NodeSocketFloat", "Bright", "Bright")?;
            engine.create_input_socket(node, "NodeSocketFloat", "Contrast", "Contrast")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
        }
        "ShaderNodeGamma" => {
            engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            let g = engine.create_input_socket(node, "NodeSocketFloat", "Gamma", "Gamma")?;
            engine.set_socket_float(g, 1.0)?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
        }
        "ShaderNodeInvert" => {
            let f = engine.create_input_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            engine.set_socket_float(f, 1.0)?;
            engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
        }
        "ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" => {
            engine.create_input_socket(node, "NodeSocketShader", "Surface", "Surface")?;
            engine.create_input_socket(node, "NodeSocketShader", "Volume", "Volume")?;
            if idname == "ShaderNodeOutputMaterial" {
                engine.create_input_socket(
                    node,
                    "NodeSocketVector",
                    "Displacement",
                    "Displacement",
                )?;
            }
        }
        "ShaderNodeBackground" | "ShaderNodeEmission" => {
            let c = engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.set_socket_color(c, [1.0, 1.0, 1.0, 1.0])?;
            let st = engine.create_input_socket(node, "NodeSocketFloat", "Strength", "Strength")?;
            engine.set_socket_float(st, 1.0)?;
            let out = if idname == "ShaderNodeBackground" {
                "Background"
            } else {
                "Emission"
            };
            engine.create_output_socket(node, "NodeSocketShader", out, out)?;
        }
        "ShaderNodeCombineXYZ" => {
            for axis in ["X", "Y", "Z"] {
                engine.create_input_socket(node, "NodeSocketFloat", axis, axis)?;
            }
            engine.create_output_socket(node, "NodeSocketVector", "Vector", "Vector")?;
        }
        "ShaderNodeSeparateXYZ" => {
            engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            for axis in ["X", "Y", "Z"] {
                engine.create_output_socket(node, "NodeSocketFloat", axis, axis)?;
            }
        }
        "ShaderNodeSeparateColor" => {
            engine.create_input_socket(node, "NodeSocketColor", "Color", "Color")?;
            for ch in ["Red", "Green", "Blue"] {
                engine.create_output_socket(node, "NodeSocketFloat", ch, ch)?;
            }
        }
        "ShaderNodeCombineColor" => {
            for ch in ["Red", "Green", "Blue"] {
                engine.create_input_socket(node, "NodeSocketFloat", ch, ch)?;
            }
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
        }
        "ShaderNodeValue" => {
            engine.create_output_socket(node, "NodeSocketFloat", "Value", "Value")?;
        }
        "ShaderNodeGroup" | "GeometryNodeGroup" | "CompositorNodeGroup" => {
            // Sockets are synchronized dynamically when node.node_tree is assigned.
        }
        "ShaderNodeRGBCurve" => {
            input_float(engine, node, "NodeSocketFloat", "Fac", 1.0, None)?;
            input_color(engine, node, "Color", [1.0, 1.0, 1.0, 1.0])?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            let _ = engine.init_curve_mapping(node, 4, 0.0, 1.0);
        }
        "ShaderNodeVectorCurve" => {
            input_float(engine, node, "NodeSocketFloat", "Fac", 1.0, None)?;
            input_vector(engine, node, "Vector", "Vector", [0.0, 0.0, 0.0])?;
            engine.create_output_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            let _ = engine.init_curve_mapping(node, 3, -1.0, 1.0);
        }
        "ShaderNodeFloatCurve" => {
            input_float(engine, node, "NodeSocketFloat", "Factor", 1.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Value", 1.0, None)?;
            engine.create_output_socket(node, "NodeSocketFloat", "Value", "Value")?;
            let _ = engine.init_curve_mapping(node, 1, 0.0, 1.0);
        }
        "ShaderNodeClamp" => {
            input_float(engine, node, "NodeSocketFloat", "Value", 1.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Min", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Max", 1.0, None)?;
            engine.create_output_socket(node, "NodeSocketFloat", "Result", "Result")?;
        }
        "ShaderNodeVectorRotate" => {
            input_vector(engine, node, "Vector", "Vector", [0.0, 0.0, 0.0])?;
            input_vector(engine, node, "Center", "Center", [0.0, 0.0, 0.0])?;
            input_vector(engine, node, "Axis", "Axis", [0.0, 0.0, 1.0])?;
            input_float(engine, node, "NodeSocketFloat", "Angle", 0.0, None)?;
            input_vector(engine, node, "Rotation", "Rotation", [0.0, 0.0, 0.0])?;
            engine.create_output_socket(node, "NodeSocketVector", "Vector", "Vector")?;
        }
        "ShaderNodeVectorTransform" => {
            input_vector(engine, node, "Vector", "Vector", [0.5, 0.5, 0.5])?;
            engine.create_output_socket(node, "NodeSocketVector", "Vector", "Vector")?;
            if engine.document().dna().find("NodeShaderVectTransform").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeShaderVectTransform",
                    &[
                        ba_core::dom::StorageField::Int("type", 0),
                        ba_core::dom::StorageField::Int("convert_from", 0),
                        ba_core::dom::StorageField::Int("convert_to", 1),
                    ],
                )?;
            }
        }
        "ShaderNodeBlackbody" => {
            input_float(engine, node, "NodeSocketFloat", "Temperature", 1500.0, None)?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
        }
        "ShaderNodeWavelength" => {
            input_float(engine, node, "NodeSocketFloat", "Wavelength", 500.0, None)?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
        }
        "ShaderNodeRGBToBW" => {
            input_color(engine, node, "Color", [0.5, 0.5, 0.5, 1.0])?;
            engine.create_output_socket(node, "NodeSocketFloat", "Val", "Val")?;
        }
        "ShaderNodeShaderToRGB" => {
            engine.create_input_socket(node, "NodeSocketShader", "Shader", "Shader")?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Alpha", "Alpha")?;
        }
        "ShaderNodeWireframe" => {
            input_float(engine, node, "NodeSocketFloat", "Size", 0.01, None)?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
        }
        "ShaderNodeBevel" => {
            input_float(engine, node, "NodeSocketFloat", "Radius", 0.05, None)?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            engine.create_output_socket(node, "NodeSocketVector", "Normal", "Normal")?;
            let _ = engine.set_json(node, "samples", serde_json::json!(4));
        }
        "ShaderNodeLightFalloff" => {
            input_float(engine, node, "NodeSocketFloat", "Strength", 100.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Smooth", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketFloat", "Quadratic", "Quadratic")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Linear", "Linear")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Constant", "Constant")?;
        }
        "ShaderNodeHairInfo" => {
            for out in ["Is Strand", "Intercept", "Length", "Thickness"] {
                engine.create_output_socket(node, "NodeSocketFloat", out, out)?;
            }
            engine.create_output_socket(
                node,
                "NodeSocketVector",
                "Tangent Normal",
                "Tangent Normal",
            )?;
            engine.create_output_socket(node, "NodeSocketFloat", "Random", "Random")?;
        }
        "ShaderNodeParticleInfo" => {
            for out in ["Index", "Random", "Age", "Lifetime"] {
                engine.create_output_socket(node, "NodeSocketFloat", out, out)?;
            }
            engine.create_output_socket(node, "NodeSocketVector", "Location", "Location")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Size", "Size")?;
            engine.create_output_socket(node, "NodeSocketVector", "Velocity", "Velocity")?;
            engine.create_output_socket(
                node,
                "NodeSocketVector",
                "Angular Velocity",
                "Angular Velocity",
            )?;
        }
        "ShaderNodeVolumeInfo" => {
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Density", "Density")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Flame", "Flame")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Temperature", "Temperature")?;
        }
        "ShaderNodePointInfo" => {
            engine.create_output_socket(node, "NodeSocketVector", "Position", "Position")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Radius", "Radius")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Random", "Random")?;
        }
        "ShaderNodeSubsurfaceScattering" => {
            input_color(engine, node, "Color", [0.8, 0.8, 0.8, 1.0])?;
            input_float(engine, node, "NodeSocketFloat", "Scale", 0.05, None)?;
            input_vector(engine, node, "Radius", "Radius", [1.0, 0.2, 0.1])?;
            input_float(engine, node, "NodeSocketFloat", "IOR", 1.4, None)?;
            input_float(engine, node, "NodeSocketFloat", "Roughness", 1.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Anisotropy", 0.0, None)?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSSRDF", "BSSRDF")?;
        }
        "ShaderNodeHoldout" => {
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "Holdout", "Holdout")?;
        }
        "ShaderNodeBsdfMetallic" => {
            input_color(engine, node, "Base Color", [0.617, 0.577, 0.540, 1.0])?;
            input_color(engine, node, "Edge Tint", [0.695, 0.726, 0.770, 1.0])?;
            input_vector(engine, node, "IOR", "IOR", [2.757, 2.513, 2.231])?;
            input_vector(engine, node, "Extinction", "Extinction", [3.867, 3.404, 3.009])?;
            input_float(engine, node, "NodeSocketFloat", "Roughness", 0.5, None)?;
            input_float(engine, node, "NodeSocketFloat", "Anisotropy", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Rotation", 0.0, None)?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            input_vector(engine, node, "Tangent", "Tangent", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfSheen" => {
            input_color(engine, node, "Color", [0.8, 0.8, 0.8, 1.0])?;
            input_float(engine, node, "NodeSocketFloat", "Roughness", 0.5, None)?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfToon" => {
            input_color(engine, node, "Color", [0.8, 0.8, 0.8, 1.0])?;
            input_float(engine, node, "NodeSocketFloat", "Size", 0.5, None)?;
            input_float(engine, node, "NodeSocketFloat", "Smooth", 0.0, None)?;
            input_vector(engine, node, "Normal", "Normal", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfHair" => {
            input_color(engine, node, "Color", [0.8, 0.8, 0.8, 1.0])?;
            input_float(engine, node, "NodeSocketFloat", "Offset", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "RoughnessU", 0.1, None)?;
            input_float(engine, node, "NodeSocketFloat", "RoughnessV", 1.0, None)?;
            input_vector(engine, node, "Tangent", "Tangent", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfHairPrincipled" => {
            input_color(engine, node, "Color", [0.0175, 0.0058, 0.0021, 1.0])?;
            input_float(engine, node, "NodeSocketFloat", "Melanin", 0.8, None)?;
            input_float(engine, node, "NodeSocketFloat", "Melanin Redness", 1.0, None)?;
            input_color(engine, node, "Tint", [1.0, 1.0, 1.0, 1.0])?;
            input_vector(
                engine,
                node,
                "Absorption Coefficient",
                "Absorption Coefficient",
                [0.2455, 0.52, 1.365],
            )?;
            input_float(engine, node, "NodeSocketFloat", "Aspect Ratio", 0.85, None)?;
            input_float(engine, node, "NodeSocketFloat", "Roughness", 0.3, None)?;
            input_float(engine, node, "NodeSocketFloat", "Radial Roughness", 0.3, None)?;
            input_float(engine, node, "NodeSocketFloat", "Coat", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "IOR", 1.55, None)?;
            input_float(engine, node, "NodeSocketFloat", "Offset", 0.0349, None)?;
            input_float(engine, node, "NodeSocketFloat", "Random Color", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Random Roughness", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Random", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Reflection", 1.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Transmission", 1.0, None)?;
            input_float(
                engine,
                node,
                "NodeSocketFloat",
                "Secondary Reflection",
                1.0,
                None,
            )?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeBsdfRayPortal" => {
            input_color(engine, node, "Color", [1.0, 1.0, 1.0, 1.0])?;
            input_vector(engine, node, "Position", "Position", [0.0, 0.0, 0.0])?;
            input_vector(engine, node, "Direction", "Direction", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Weight", 0.0, None)?;
            engine.create_output_socket(node, "NodeSocketShader", "BSDF", "BSDF")?;
        }
        "ShaderNodeTexBrick" => {
            input_vector(engine, node, "Vector", "Vector", [0.0, 0.0, 0.0])?;
            input_color(engine, node, "Color1", [0.8, 0.8, 0.8, 1.0])?;
            input_color(engine, node, "Color2", [0.2, 0.2, 0.2, 1.0])?;
            input_color(engine, node, "Mortar", [0.0, 0.0, 0.0, 1.0])?;
            input_float(engine, node, "NodeSocketFloat", "Scale", 5.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Mortar Size", 0.02, None)?;
            input_float(engine, node, "NodeSocketFloat", "Mortar Smooth", 0.1, None)?;
            input_float(engine, node, "NodeSocketFloat", "Bias", 0.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Brick Width", 0.5, None)?;
            input_float(engine, node, "NodeSocketFloat", "Row Height", 0.25, None)?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            if engine.document().dna().find("NodeTexBrick").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeTexBrick",
                    &[
                        ba_core::dom::StorageField::Floats("offset", &[0.5]),
                        ba_core::dom::StorageField::Int("offset_freq", 2),
                        ba_core::dom::StorageField::Floats("squash", &[1.0]),
                        ba_core::dom::StorageField::Int("squash_freq", 2),
                    ],
                )?;
            }
        }
        "ShaderNodeTexMagic" => {
            input_vector(engine, node, "Vector", "Vector", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Scale", 5.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Distortion", 1.0, None)?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            if engine.document().dna().find("NodeTexMagic").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeTexMagic",
                    &[ba_core::dom::StorageField::Int("depth", 2)],
                )?;
            }
        }
        "ShaderNodeTexGabor" => {
            input_vector(engine, node, "Vector", "Vector", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Scale", 5.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Frequency", 2.0, None)?;
            input_float(engine, node, "NodeSocketFloat", "Anisotropy", 1.0, None)?;
            input_float(
                engine,
                node,
                "NodeSocketFloat",
                "Orientation",
                std::f32::consts::FRAC_PI_4,
                None,
            )?;
            input_vector(
                engine,
                node,
                "Orientation_001",
                "Orientation",
                [1.0, 1.0, 1.0],
            )?;
            engine.create_output_socket(node, "NodeSocketFloat", "Value", "Value")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Phase", "Phase")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Intensity", "Intensity")?;
            if engine.document().dna().find("NodeTexGabor").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeTexGabor",
                    &[ba_core::dom::StorageField::Int("type", 0)],
                )?;
            }
        }
        "ShaderNodeTexIES" => {
            input_vector(engine, node, "Vector", "Vector", [0.0, 0.0, 0.0])?;
            input_float(engine, node, "NodeSocketFloat", "Strength", 1.0, None)?;
            engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Fac")?;
            if engine.document().dna().find("NodeShaderTexIES").is_some() {
                engine.set_node_storage(
                    node,
                    "NodeShaderTexIES",
                    &[ba_core::dom::StorageField::Int("mode", 0)],
                )?;
            }
        }
        "ShaderNodeTexPointDensity" => {
            input_vector(engine, node, "Vector", "Vector", [0.0, 0.0, 0.0])?;
            engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
            engine.create_output_socket(node, "NodeSocketFloat", "Density", "Density")?;
            if engine
                .document()
                .dna()
                .find("NodeShaderTexPointDensity")
                .is_some()
            {
                engine.set_node_storage(
                    node,
                    "NodeShaderTexPointDensity",
                    &[
                        ba_core::dom::StorageField::Int("point_source", 0),
                        ba_core::dom::StorageField::Floats("radius", &[0.3]),
                        ba_core::dom::StorageField::Int("resolution", 100),
                    ],
                )?;
            }
        }
        _ => engine.populate_stock_node_sockets(tree, node)?,
    }
    Ok(())
}

/// Resolve a caller-authorized media path on disk (expanding `~` / `//` and confining to `run.jail`
/// when `script.run` was given a `root`). Never called for file-carried `.blend` programs.
fn resolve_caller_media_path(run: &Run<'_>, raw_path: &str, what: &str) -> Rna<std::path::PathBuf> {
    if run.policy.confined() {
        return Err(ShimError::unsupported(
            "file access denied in confined script",
        ));
    }
    if raw_path.is_empty() {
        return Err(ShimError::unsupported(format!(
            "Cannot read '': empty {what} filepath"
        )));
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
        let resolved = run
            .jail
            .resolve(what, &expanded, false)
            .map_err(|msg| ShimError::unsupported(format!("Cannot read '{raw_path}': {msg}")))?;
        if !resolved.is_file() {
            return Err(ShimError::unsupported(format!(
                "Cannot read '{raw_path}': no such file"
            )));
        }
        return Ok(resolved);
    }
    let candidate = std::path::PathBuf::from(&expanded);
    if !candidate.is_file() {
        return Err(ShimError::unsupported(format!(
            "Cannot read '{raw_path}': no such file"
        )));
    }
    Ok(candidate)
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

fn tree_interface_items(args: Vec<HostValue>) -> Host {
    step("NodeTree", |run| {
        let tree = run.refs.record(number(&args, 0)?)?;
        let items = run.engine.tree_interface_sockets(tree)?;
        Ok(HostValue::array(items.into_iter().map(
            |(identifier, name, stype, desc, is_out)| {
                HostValue::object([
                    ("identifier", HostValue::from(identifier)),
                    ("name", HostValue::from(name)),
                    ("socket_type", HostValue::from(stype.as_str())),
                    ("bl_socket_idname", HostValue::from(stype)),
                    ("description", HostValue::from(desc)),
                    (
                        "in_out",
                        HostValue::from(if is_out { "OUTPUT" } else { "INPUT" }),
                    ),
                    ("item_type", HostValue::from("SOCKET")),
                ])
            },
        )))
    })
}

fn tree_interface_new_socket(args: Vec<HostValue>) -> Host {
    step("NodeTree", |run| {
        let tree = run.refs.record(number(&args, 0)?)?;
        let name = text(&args, 1)?;
        let in_out = text(&args, 2)?;
        let socket_type = text(&args, 3)?;
        let desc = text(&args, 4)?;
        run.touched = true;
        let (identifier, name, stype, is_out) =
            run.engine
                .tree_interface_new_socket(tree, &name, &in_out, &socket_type, &desc)?;
        Ok(HostValue::object([
            ("identifier", HostValue::from(identifier)),
            ("name", HostValue::from(name)),
            ("socket_type", HostValue::from(stype.as_str())),
            ("bl_socket_idname", HostValue::from(stype)),
            ("description", HostValue::from(desc)),
            (
                "in_out",
                HostValue::from(if is_out { "OUTPUT" } else { "INPUT" }),
            ),
            ("item_type", HostValue::from("SOCKET")),
        ]))
    })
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
        let raw: Value = serde_json::from_str(&text(&args, 2)?)
            .map_err(|_| ShimError::invalid("id_properties_ui: invalid options"))?;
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
    let resolved = with_run(|run| {
        let p = resolve_caller_media_path(run, raw_path, what)?;
        run.commands.media_imported(run.engine, Some(&p));
        Ok(p)
    });
    match resolved {
        Some(res) => res,
        None => {
            let expanded = crate::expand_path(raw_path, &engine.file_path())
                .map_err(|e| ShimError::unsupported(e.message))?;
            let p = std::path::PathBuf::from(expanded);
            if !p.is_file() {
                return Err(ShimError::unsupported(format!(
                    "Cannot read '{raw_path}': no such file"
                )));
            }
            Ok(p)
        }
    }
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

fn curves_attr_new_fn(args: Vec<HostValue>) -> Host {
    step("Curves", |run| {
        let cv = run.refs.record(number(&args, 0)?)?;
        let name = text(&args, 1)?;
        let ty = text(&args, 2)?;
        let domain = text(&args, 3)?;
        let width = match ty.as_str() {
            "FLOAT" => 1,
            "FLOAT2" => 2,
            "FLOAT_VECTOR" => 3,
            "FLOAT_COLOR" => 4,
            _ => {
                return Err(ShimError::unsupported(format!(
                    "Curves attribute type '{ty}' not supported"
                )));
            }
        };
        let count = if domain == "CURVE" {
            run.engine.curves_curve_count(cv)?
        } else {
            run.engine.curves_point_count(cv)?
        };
        let zeros = vec![0.0_f32; count * width];
        run.touched = true;
        run.engine
            .curves_attribute_set_floats(cv, &name, &domain, width, &zeros)?;
        Ok(HostValue::from(name))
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

pub(super) fn functions() -> HostValue {
    let direct: &[(&str, Direct)] = &[
        ("cvforeach", curves_foreach),
        ("hi", host_items),
        ("global", global_set),
        ("gget", global_get),
        ("gset", global_set),
        ("Vector", vector),
    ];
    let plain: &[(&str, Plain)] = &[
        ("opbegin", operator_begin),
        ("utf8val", repair_utf8),
        ("opend", operator_end),
        ("mslots", material_slots),
        ("mspop", material_slot_pop),
        ("msset", material_slot_set),
        ("mslink", material_slot_link),
        ("crget", color_ramp_get),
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
        ("key", item_named),
        ("items", items),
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
        ("ntitems", tree_interface_items),
        ("spline", legacy_spline),
        ("ntsock", tree_interface_new_socket),
        ("iddata", id_data),
        ("uid", session_uid),
        ("warn", warn),
        ("copyid", copy_id_fn),
        ("purge", orphans_purge_fn),
        ("collclear", collection_clear_fn),
        ("ntact", node_tree_active_fn),
        ("cvlen", curves_len_fn),
        ("cvattrnew", curves_attr_new_fn),
    ];
    let mut entries: Vec<(psychoscript::HostString, HostValue)> = direct
        .iter()
        .chain([render::DIRECT, mesh_edit::DIRECT, animation::DIRECT].into_iter().flatten())
        .copied()
        .map(|(name, f)| {
            // `new Vector(...)` makes one as `Vector(...)` does.
            let function = HostFunction::direct(f);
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
    ];
    entries.extend(plain.iter().chain(lanes.into_iter().flatten()).copied().map(|(name, f)| {
        (
            name.into(),
            HostValue::Function(HostFunction::new(move |args, _| f(args))),
        )
    }));
    entries.push((
        "op".into(),
        HostValue::Function(HostFunction::new(|args, _| super::ops::call(args))),
    ));
    entries.push((
        "hasop".into(),
        HostValue::Function(HostFunction::new(|args, _| super::ops::has(args))),
    ));
    entries.push((
        "knownop".into(),
        HostValue::Function(HostFunction::new(|args, _| super::ops::known(args))),
    ));
    entries.push(("windows".into(), HostValue::Bool(cfg!(windows))));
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
