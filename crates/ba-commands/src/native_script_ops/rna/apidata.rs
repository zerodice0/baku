use super::*;
use crate::handlers::assets::{Journal, SessionFiles};
use crate::native_assets_ops::files::{FileHost, Output};
use ba_core::dom::NativeEngine;
use serde_json::value::RawValue;
use std::{collections::{HashMap, HashSet}, path::Path, sync::{LazyLock, OnceLock}};

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("apidata", call),
    ("apidatameta", metadata),
    ("acycles", cycles_member),
];

#[derive(Default)]
pub(in crate::native_script_ops) struct ApiGraphs {
    snapshots: std::collections::HashMap<Handle, ba_core::dom::Checkpoint>,
    tags: std::collections::HashMap<Handle, u8>,
}
type MainSlot = (NativeEngine, ba_core::dom::Checkpoint);
/// Switches document ownership only for accesses through an isolated Main wrapper.
#[derive(Default)]
pub(in crate::native_script_ops) struct TempMains {
    mains: Vec<Option<Box<MainSlot>>>,
    active: Vec<usize>,
}
impl TempMains {
    fn start(&mut self, path: &str) -> Rna<usize> {
        let engine = NativeEngine::apidata_temporary(path)?;
        let clean = engine.checkpoint();
        let slot = Box::new((engine, clean));
        if let Some(i) = self.mains.iter().position(Option::is_none) {
            self.mains[i] = Some(slot);
            return Ok(i);
        }
        self.mains.push(Some(slot));
        Ok(self.mains.len() - 1)
    }
    fn enter(
        &mut self,
        id: usize,
        engine: &mut NativeEngine,
        clean: &mut ba_core::dom::Checkpoint,
    ) -> Rna<()> {
        if self.active.contains(&id) {
            return Err(ShimError::value("temporary Main is already active"));
        }
        let slot = self
            .mains
            .get_mut(id)
            .and_then(Option::as_deref_mut)
            .ok_or_else(|| ShimError::removed("temporary Main is closed"))?;
        std::mem::swap(engine, &mut slot.0);
        std::mem::swap(clean, &mut slot.1);
        self.active.push(id);
        Ok(())
    }
    fn leave(&mut self, engine: &mut NativeEngine, clean: &mut ba_core::dom::Checkpoint) {
        if let Some(id) = self.active.pop() {
            let slot = self.mains[id].as_mut().expect("active Main slot");
            std::mem::swap(engine, &mut slot.0);
            std::mem::swap(clean, &mut slot.1);
        }
    }
    pub(in crate::native_script_ops) fn restore(
        &mut self,
        engine: &mut NativeEngine,
        clean: &mut ba_core::dom::Checkpoint,
    ) {
        while !self.active.is_empty() {
            self.leave(engine, clean);
        }
    }
    fn close(&mut self, id: usize) -> Rna<()> {
        if self.active.contains(&id) {
            return Err(ShimError::value("cannot close an active Main"));
        }
        self.mains
            .get_mut(id)
            .ok_or_else(|| ShimError::removed("temporary Main is closed"))?
            .take();
        Ok(())
    }
}

static CYCLES_TYPES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("apidata_cycles.json")).expect("Blender Cycles RNA metadata")
});

fn cycles_member(args: Vec<HostValue>) -> Host {
    step("Cycles settings", |run| {
        let owner = run.refs.record(number(&args, 0)?)?;
        let group = text(&args, 1)?;
        let key = text(&args, 2)?;
        let label = match (run.engine.value(owner)?.ty(), group.as_str()) {
            ("Scene", "cycles") => "CyclesRenderSettings",
            ("Scene", "cycles_curves") => "CyclesCurveRenderSettings",
            ("Object", "cycles") => "CyclesObjectSettings",
            ("Mesh", "cycles") => "CyclesMeshSettings",
            ("Material", "cycles") => "CyclesMaterialSettings",
            ("Lamp", "cycles") => "CyclesLightSettings",
            ("Camera", "cycles_custom") => "CyclesCustomCameraSettings",
            ("World", "cycles") => "CyclesWorldSettings",
            ("World", "cycles_visibility") => "CyclesVisibilitySettings",
            ("ViewLayer", "cycles") => "CyclesRenderLayerSettings",
            _ => {
                return Err(ShimError::rna_type(
                    "not a registered Cycles settings group",
                ));
            }
        };
        if args.get(4).is_some() {
            return Ok(HostValue::Bool(
                run.engine.settings_member(owner, &group, &key)?.is_some(),
            ));
        }
        let property = CYCLES_TYPES[label]["properties"]
            .get(&key)
            .or_else(|| CYCLES_TYPES["PropertyGroup"]["properties"].get(&key));
        let Some(property) = property else {
            return if args.get(3).is_none() {
                Ok(HostValue::Undefined)
            } else {
                Err(ShimError::rna_type(format!(
                    "{label}.{key} is not a property"
                )))
            };
        };
        let kind = property["type"].as_str().unwrap_or_default();
        if let Some(arg) = args.get(3) {
            if property["is_readonly"] == true {
                return Err(ShimError::read_only(format!("{label}.{key}")));
            }
            let value = to_json(arg)?;
            let wrong_type = || ShimError::rna_type(format!("{label}.{key}: expected {kind}"));
            let stored = match kind {
                "BOOLEAN" => json!(i64::from(value.as_bool().ok_or_else(wrong_type)?)),
                "INT" => json!(value.as_i64().ok_or_else(wrong_type)?.clamp(
                    property["hard_min"].as_i64().unwrap_or(i32::MIN.into()),
                    property["hard_max"].as_i64().unwrap_or(i32::MAX.into()),
                )),
                "FLOAT" => json!(
                    value.as_f64().ok_or_else(wrong_type)?.clamp(
                        property["hard_min"]
                            .as_f64()
                            .unwrap_or(-f64::from(f32::MAX)),
                        property["hard_max"].as_f64().unwrap_or(f64::from(f32::MAX)),
                    )
                ),
                "STRING" if value.is_string() => value,
                "ENUM" => {
                    let item = value.as_str().ok_or_else(wrong_type)?;
                    json!(
                        property["enum_items"][item]["value"]
                            .as_i64()
                            .ok_or_else(|| ShimError::rna_type(format!(
                                "enum {item:?} not found"
                            )))?
                    )
                }
                _ => return Err(wrong_type()),
            };
            run.engine.set_registered_group_value(owner, &group, &key, stored)?;
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        let raw = run.engine.settings_member(owner, &group, &key)?;
        let raw = raw.as_ref();
        let default = property
            .get("default_array")
            .or_else(|| property.get("default"));
        let value = match (kind, raw) {
            ("BOOLEAN", Some(stored)) => {
                return Ok(HostValue::Bool(
                    stored
                        .as_bool()
                        .unwrap_or_else(|| stored.as_i64().is_some_and(|x| x != 0)),
                ));
            }
            ("ENUM", Some(stored)) => stored
                .as_i64()
                .and_then(|code| {
                    property["enum_items"]
                        .as_object()?
                        .values()
                        .find(|item| item["value"].as_i64() == Some(code))
                        .and_then(|item| item.get("identifier"))
                })
                .or(default),
            _ => raw.or(default),
        };
        Ok(value.map_or(HostValue::Undefined, HostValue::from_json))
    })
}

/// Index the generated metadata without decoding property tables for types
/// the script never uses.
struct MetadataTable(HashMap<String, (&'static RawValue, OnceLock<Value>)>);

impl MetadataTable {
    fn new(source: &'static str) -> Self {
        let entries: HashMap<String, &RawValue> =
            serde_json::from_str(source).expect("generated Blender metadata");
        Self(entries.into_iter().map(|(name, raw)| (name, (raw, OnceLock::new()))).collect())
    }

    fn get(&self, name: &str) -> Option<&Value> {
        let (raw, parsed) = self.0.get(name)?;
        Some(parsed.get_or_init(|| serde_json::from_str(raw.get()).expect("generated Blender metadata")))
    }
}

static TYPES: LazyLock<MetadataTable> =
    LazyLock::new(|| MetadataTable::new(include_str!("apidata_rna.json")));

pub(in crate::native_script_ops) fn numeric_property_default(ty: &str, path: &str, index: usize) -> Option<f32> {
    let mut ty = TYPES.get(ty)?;
    loop {
        if let Some(property) = ty["properties"].get(path) {
            if !matches!(property["type"].as_str(), Some("FLOAT" | "INT" | "BOOLEAN")) { return Some(0.); }
            let value = property.get("default_array").and_then(|v| v.get(index)).or_else(|| property.get("default"))?;
            return value.as_f64().map(|v| v as f32).or_else(|| value.as_bool().map(|v| if v { 1. } else { 0. }));
        }
        ty = TYPES.get(ty["base"].as_str()?)?;
    }
}

static NODES: LazyLock<MetadataTable> =
    LazyLock::new(|| MetadataTable::new(include_str!("apidata_nodes.json")));

pub(in crate::native_script_ops) fn builtin_keying_set(index: usize) -> Option<&'static str> {
    NODES.get("$keying_sets")?.get(index)?.get(0)?.as_str()
}

fn metadata(args: Vec<HostValue>) -> Host {
    let table = optional_text(&args, 0).unwrap_or_default();
    let key = optional_text(&args, 1).unwrap_or_default();
    let find_type = |name: &str| TYPES.get(name).or_else(|| CYCLES_TYPES.get(name));
    if table == "property_names" {
        // A typo hint only needs identifiers. Do not marshal enum items,
        // parameter defaults, or complete bl_rna objects to the VM.
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        let mut entry = find_type(&key);
        while let Some(data) = entry {
            if let Some(properties) = data["properties"].as_object() {
                for name in properties.keys() {
                    if seen.insert(name.as_str()) {
                        names.push(HostValue::from(name.as_str()));
                    }
                }
            }
            entry = data["base"].as_str().and_then(find_type);
        }
        return Ok(HostValue::array(names));
    }
    let data = if table == "node" {
        NODES.get(&key)
    } else {
        find_type(&key)
    };
    Ok(data.map_or(HostValue::Null, HostValue::from_json))
}
fn handles(run: &mut Run<'_>, v: impl IntoIterator<Item = Handle>) -> HostValue {
    HostValue::array(v.into_iter().map(|h| wrap_record(run, h)))
}
fn pointer(run: &mut Run<'_>, h: Option<Handle>) -> HostValue {
    h.map_or(HostValue::Null, |h| wrap_record(run, h))
}
fn boolean(args: &[HostValue], i: usize) -> bool {
    matches!(args.get(i), Some(HostValue::Bool(true)))
}
fn json_arg(args: &[HostValue], i: usize) -> Rna<Value> {
    args.get(i)
        .map(to_json)
        .transpose()
        .map(|x| x.unwrap_or(Value::Null))
}
fn integer(args: &[HostValue], i: usize) -> Rna<i64> {
    let f = number(args, i)?;
    if !f.is_finite() || f.fract() != 0. || f.abs() > i64::MAX as f64 {
        return Err(ShimError::value("expected a whole number"));
    }
    Ok(f as i64)
}
fn file_capability(op: &str) -> Option<(&'static str, &'static str)> {
    Some(match op {
        "text_load" => ("BlendDataTexts", "load"),
        "movieclip_load" => ("BlendDataMovieClips", "load"),
        "sound_load" => ("BlendDataSounds", "load"),
        "text_write" => ("Text", "write"),
        "text_modified" => ("Text", "is_modified"),
        "asset_generate_preview" => ("ID", "asset_generate_preview"),
        "image_save" => ("Image", "save"),
        "image_save_render" => ("Image", "save_render"),
        "clip_fps" => ("MovieClip", "fps"),
        "clip_reload" => ("MovieClip", "reload"),
        _ => return None,
    })
}
fn scene_field(v: ba_blend::Value<'_>, name: &str) -> Value {
    let n = v.int("r.im_format.imtype");
    match name {
        "file_extension" => json!(extension(n)),
        "is_movie_format" => json!(n == 24),
        "has_multiple_engines" => json!(true),
        _ => Value::Null,
    }
}
fn extension(n: i64) -> &'static str {
    match n {
        0 | 14 => ".tga",
        1 => ".rgb",
        4 => ".jpg",
        20 => ".bmp",
        21 => ".hdr",
        22 => ".tif",
        23 | 28 => ".exr",
        24 => ".mp4",
        26 => ".cin",
        27 => ".dpx",
        30 => ".jp2",
        35 => ".webp",
        _ => ".png",
    }
}

pub(super) fn get(run: &mut Run<'_>, reference: &RnaRef, k: &str) -> Rna<Option<HostValue>> {
    if matches!(reference, RnaRef::Data) {
        return Ok(Some(match k {
            "is_saved" => HostValue::Bool(!run.engine.file_path().is_empty()),
            "version" | "use_autopack" => HostValue::from_json(&run.engine.apidata_global(k)),
            _ => return Ok(None),
        }));
    }
    let RnaRef::Record(h) = *reference else {
        return Ok(None);
    };
    if matches!(k.rsplit('.').next(), Some("brush" | "brush_asset_reference" | "cavity_curve" | "mesh_automasking_settings" | "palette"))
        && let Some(target) = run.engine.apidata_paint_pointer(h, k)?
    {
        return Ok(Some(match target {
            Some(h) => wrap(run, RnaRef::Record(h)),
            None => HostValue::Null,
        }));
    }
    if matches!(k, "unified_paint_settings" | "image_paint.unified_paint_settings")
        && (run.engine.value(h)?.field("paint.unified_paint_settings").is_some()
            || run.engine.value(h)?.field("imapaint.paint.unified_paint_settings").is_some())
    {
        return Ok(Some(HostValue::from_json(&json!({"__rna_subrecord": true}))));
    }
    let json = match k {
        "users" => return Ok(None),
        "name_full"
        | "is_embedded_data"
        | "is_library_indirect"
        | "is_missing"
        | "is_linked_packed"
        | "is_runtime_data"
        | "use_extra_user"
        | "deep_hash" => run.engine.apidata_id_get(h, k)?,
        "render.file_extension" | "render.is_movie_format" | "render.has_multiple_engines"
            if run.engine.kind(h)? == Kind::Scene =>
        {
            Some(scene_field(
                run.engine.value(h)?,
                k.trim_start_matches("render."),
            ))
        }
        _ => None,
    };
    Ok(json.as_ref().map(HostValue::from_json))
}

pub(super) fn create_meta_element(
    run: &mut Run<'_>,
    owner: Handle,
    args: &[HostValue],
) -> Rna<Handle> {
    let ty = optional_text(args, 1).or_else(|| {
        args.get(1)
            .and_then(|v| v.get("type"))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    });
    run.engine
        .apidata_mball_element(owner, ty.as_deref().unwrap_or("BALL"))
}
pub(super) fn creates(k: Kind) -> bool {
    matches!(k, Kind::LightProbe | Kind::Brush)
}
pub(super) fn create(run: &mut Run<'_>, k: Kind, args: &[HostValue]) -> Rna<Handle> {
    let n = text(args, 1)?;
    let opt = args.get(2);
    let property = if k == Kind::Brush { "mode" } else { "type" };
    let mode = optional_text(args, 2).or_else(|| {
        opt.and_then(|v| v.get(property))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    });
    run.engine.transaction(|e| {
        let h = e.create(k, &n)?;
        if let Some(mode) = mode {
            if k == Kind::Brush {
                e.apidata_brush_mode(h, &mode)?;
            } else {
                e.set_json(h, "type", json!(mode))?;
            }
        }
        Ok(h)
    })
}

fn guarded_step(
    capability: Option<(&str, &str)>,
    f: impl FnOnce(&mut Run<'_>) -> Rna<HostValue>,
) -> Host {
    with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        if let Some((ty, name)) = capability
            && let Some(error) = run.policy.function_refusal(ty, name)
        {
            return Err(refused(run, error));
        }
        f(run).map_err(|error| thrown(&error))
    })
    .unwrap_or_else(|| Err(not_serving("bpy RNA")))
}

fn call(args: Vec<HostValue>) -> Host {
    let op = text(&args, 0).map_err(|error| thrown(&error))?;
    let capability = file_capability(&op).or_else(|| {
        (op == "image_meta"
            && matches!(args.get(2), Some(HostValue::String(key)) if key == "frame_duration"))
        .then_some(("Image", "frame_duration"))
    });
    guarded_step(capability, |run| {
        match op.as_str() {
            "temp_start" => {
                let path = optional_text(&args, 1).unwrap_or_else(|| run.engine.file_path());
                return Ok(HostValue::Number(run.apidata_mains.start(&path)? as f64));
            }
            "temp_enter" => {
                run.apidata_mains
                    .enter(integer(&args, 1)? as usize, run.engine, &mut run.clean)?;
                return Ok(HostValue::Undefined);
            }
            "temp_leave" => {
                run.apidata_mains.leave(run.engine, &mut run.clean);
                return Ok(HostValue::Undefined);
            }
            "temp_close" => {
                run.apidata_mains.close(integer(&args, 1)? as usize)?;
                return Ok(HostValue::Undefined);
            }
            "all" => {
                let ids = run.engine.apidata_ids();
                return Ok(handles(run, ids));
            }
            "autopack" => {
                run.engine.apidata_set_autopack(boolean(&args, 1))?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "user_map" => {
                let rows = run.engine.apidata_user_graph()?;
                return Ok(HostValue::array(rows.into_iter().map(|(a, b)| {
                    HostValue::array([wrap_record(run, a), wrap_record(run, b)])
                })));
            }
            "batch_remove" => {
                let Some(HostValue::Array(refs)) = args.get(1) else {
                    return Err(ShimError::value("batch_remove expects IDs"));
                };
                let ids = refs
                    .iter()
                    .map(|r| record_of(run, r.as_ref()))
                    .collect::<Rna<HashSet<_>>>()?;
                run.engine.transaction(|e| {
                    let mut ids: Vec<_> = ids.into_iter().collect();
                    ids.sort_by_key(|&h| e.kind(h).ok() != Some(Kind::Object));
                    for h in ids {
                        if e.kind(h)? == Kind::Object {
                            e.remove_object_unlinking(h)?;
                        } else {
                            e.remove(h)?;
                        }
                    }
                    Ok(())
                })?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "text_load" | "movieclip_load" | "sound_load" => return load(run, &op, &args),
            "file_generation" => return Ok(HostValue::Number(run.engine.file_generation() as f64)),
            "context_records" => {
                let list = match text(&args, 1)?.as_str() {
                    "screens" => Kind::Screen,
                    "workspaces" => Kind::WorkSpace,
                    "window_managers" => Kind::WindowManager,
                    _ => return Err(ShimError::value("unknown context record set")),
                };
                let v = run.engine.items(list);
                return Ok(handles(run, v));
            }
            _ => {}
        }
        let h = run.refs.record(number(&args, 1)?)?;
        let out = match op.as_str() {
            "idflags" => {
                let prop = text(&args, 2)?;
                if args.len() > 3 {
                    run.engine.apidata_id_tag(h, &prop, boolean(&args, 3))?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    run.engine
                        .apidata_id_get(h, &prop)?
                        .as_ref()
                        .map_or(HostValue::Undefined, HostValue::from_json)
                }
            }
            "preview" | "preview_ensure" => {
                let result = run.engine.apidata_preview(h, op == "preview_ensure")?;
                run.touched |= op == "preview_ensure" && result.is_some();
                pointer(run, result)
            }
            "asset_generate_preview" => {
                let v = run.engine.value(h)?;
                match v.ty() {
                    "Image" => {
                        let pixels = render::image_pixels_for_run(run, h)?;
                        run.engine.apidata_generate_image_preview(h, &pixels)?;
                        run.touched = true;
                    }
                    "Tex" => {
                        texture_preview(run, h)?;
                        run.touched = true;
                    }
                    "Material" | "World" | "Light" | "bAction" | "Collection" | "Object"
                    | "Scene" => {
                        run.warnings.push(format!(
                            "{}: automatic {} asset preview is not evaluated",
                            v.id_name(),
                            v.ty()
                        ));
                    }
                    _ => {}
                }
                HostValue::Undefined
            }
            "id_pointer" => {
                let value = run.engine.apidata_id_pointer(h, &text(&args, 2)?)?;
                pointer(run, value)
            }
            "id_type" => {
                let v = run.engine.value(h)?;
                HostValue::from(if v.ty() == "ID" {
                    v.string("name").get(..2).unwrap_or("")
                } else {
                    run.engine.kind(h)?.code()
                })
            }
            "rename" => {
                run.touched = true;
                HostValue::from(run.engine.apidata_rename(
                    h,
                    &text(&args, 2)?,
                    optional_text(&args, 3).as_deref().unwrap_or("NEVER"),
                )?)
            }
            "user_clear" => {
                run.engine.apidata_user_clear(h)?;
                run.touched = true;
                HostValue::Undefined
            }
            "user_remap" => {
                let target = record_of(run, args.get(2))?;
                run.engine.apidata_user_remap(h, target)?;
                run.touched = true;
                HostValue::Undefined
            }
            "user_of_id" => {
                let target = record_of(run, args.get(2))?;
                HostValue::Number(
                    run.engine
                        .apidata_user_graph()?
                        .into_iter()
                        .filter(|&(s, t)| s == h && t == target)
                        .count() as f64,
                )
            }
            "animation_data_clear" => {
                run.engine.apidata_animation_clear(h)?;
                run.touched = true;
                HostValue::Undefined
            }
            "update_tag" => {
                let kind = run.engine.kind(h)?;
                let refresh = json_arg(&args, 2)?;
                let flags = refresh.as_array();
                if flags.is_some_and(|a| {
                    a.iter().any(|v| match v.as_str() {
                        Some("TIME") => kind == Kind::Other,
                        Some("OBJECT" | "DATA") => kind != Kind::Object,
                        _ => true,
                    })
                }) {
                    return Err(ShimError::value(
                        "ID is not compatible with the specified 'refresh' options",
                    ));
                }
                let bits = flags.into_iter().flatten().fold(0, |bits, flag| {
                    bits | match flag.as_str() {
                        Some("OBJECT") => 1,
                        Some("DATA") => 2,
                        _ => 0,
                    }
                });
                let bits = if bits == 0 && flags.is_none_or(Vec::is_empty) {
                    match kind {
                        Kind::Object => 3,
                        Kind::Material
                        | Kind::World
                        | Kind::Texture
                        | Kind::Image
                        | Kind::ShaderNodeTree => 4,
                        Kind::Mesh
                        | Kind::Curve
                        | Kind::Curves
                        | Kind::Lattice
                        | Kind::MetaBall
                        | Kind::PointCloud => 2,
                        _ => 0,
                    }
                } else {
                    bits
                };
                *run.apidata_graphs.tags.entry(h).or_default() |= bits;
                HostValue::Undefined
            }
            "text_pos" => {
                let mut p = run.engine.apidata_text_positions(h)?;
                if args.len() > 2 {
                    let index = integer(&args, 2)?.clamp(0, 3) as usize;
                    let val = integer(&args, 3)?;
                    p[index / 2][index % 2] = val;
                    if index % 2 == 0 {
                        if val < 0 {
                            p[index / 2][0] = i64::MAX;
                        }
                        p[index / 2][1] = 0;
                    }
                    run.engine.apidata_text_cursor(h, p[0], p[1], false)?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    HostValue::from_json(&json!(p))
                }
            }
            "text_select" => {
                let p = [integer(&args, 2)?, integer(&args, 3)?];
                let q = [integer(&args, 4)?, integer(&args, 5)?];
                run.engine.apidata_text_cursor(h, p, q, true)?;
                run.touched = true;
                HostValue::Undefined
            }
            "text_body" => {
                let body = optional_text(&args, 2);
                if body.is_some() {
                    run.touched = true;
                }
                HostValue::from(run.engine.apidata_text_line(h, body.as_deref())?)
            }
            "text_write" => {
                run.engine
                    .apidata_text_region(h, None, Some(&text(&args, 2)?), true)?;
                run.touched = true;
                HostValue::Undefined
            }
            "text_region" => {
                let range = json_arg(&args, 2)?;
                let range = if range.is_null() {
                    None
                } else {
                    Some(serde_json::from_value(range).map_err(|_| {
                        ShimError::value("expected [[line, column], [line, column]]")
                    })?)
                };
                let body = optional_text(&args, 3);
                let v = run
                    .engine
                    .apidata_text_region(h, range, body.as_deref(), false)?;
                run.touched |= body.is_some() || range.is_some();
                if body.is_some() {
                    HostValue::Undefined
                } else {
                    HostValue::from(v)
                }
            }
            "text_modified" => {
                let path = run.engine.text_filepath(h)?;
                if path.is_empty() {
                    HostValue::Bool(false)
                } else {
                    let readable = resolve_caller_media_path(run, &path, "Text.is_modified");
                    let body = run.engine.text_string(h)?;
                    let changed = match readable {
                        Ok(p) => read_bounded(&p)?.as_slice() != body.as_bytes(),
                        Err(_) => true,
                    };
                    HostValue::Bool(changed)
                }
            }
            "lattice_dims" => {
                let mut dims = run.engine.apidata_lattice_dims(h)?;
                if args.len() > 2 {
                    dims[integer(&args, 2)?.clamp(0, 2) as usize] =
                        integer(&args, 3)?.clamp(1, 64) as usize;
                    run.engine.apidata_lattice_resize(h, dims)?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    HostValue::from_json(&json!(dims))
                }
            }
            "lattice_point" => {
                let value = if args.len() > 4 {
                    run.touched = true;
                    Some(json_arg(&args, 4)?)
                } else {
                    None
                };
                HostValue::from_json(&run.engine.apidata_lattice_point(
                    h,
                    integer(&args, 2)?.max(0) as usize,
                    &text(&args, 3)?,
                    value,
                )?)
            }
            "mball_element" => {
                let el = run.engine.apidata_mball_element(
                    h,
                    optional_text(&args, 2).as_deref().unwrap_or("BALL"),
                )?;
                run.touched = true;
                wrap_record(run, el)
            }
            "meta_vector" => HostValue::from_json(&run.engine.apidata_meta_vector(
                h,
                &text(&args, 2)?,
                if args.len() > 3 {
                    run.touched = true;
                    Some(json_arg(&args, 3)?)
                } else {
                    None
                },
            )?),
            "layer_has_objects" | "layer_has_selected" => {
                let layer = if args.len() > 2 {
                    record_of(run, args.get(2))?
                } else {
                    run.engine.view_layer()?
                };
                HostValue::Bool(run.engine.apidata_layer_visibility(
                    h,
                    layer,
                    op == "layer_has_selected",
                )?)
            }
            "layer_visible" => {
                let checkpoint = run
                    .apidata_graphs
                    .snapshots
                    .iter()
                    .find(|(layer, _)| layer.owner() == h.owner())
                    .map(|(_, c)| c)
                    .unwrap_or(&run.clean);
                HostValue::Bool(run.engine.apidata_layer_visible(h, checkpoint.document())?)
            }
            "layer_collection" => {
                let lc = run.engine.apidata_layer_collection(h)?;
                pointer(run, lc)
            }
            "frame_current" => {
                let set = if args.len() > 3 {
                    run.touched = true;
                    Some(number(&args, 3)?)
                } else {
                    None
                };
                HostValue::Number(run.engine.apidata_frame(h, set, boolean(&args, 2))?)
            }
            "frame_path" => HostValue::from(frame_path(run.engine, h, &json_arg(&args, 2)?)?),
            "statistics" => HostValue::from(statistics(run, h, record_of(run, args.get(2))?)?),
            "refresh_passes" => {
                run.engine.refresh_compositor_render_layers()?;
                forward_evaluation_warnings(run);
                HostValue::Undefined
            }
            "swap_link" => {
                run.engine
                    .apidata_swap_link_ids(h, record_of(run, args.get(2))?)?;
                run.touched = true;
                HostValue::Undefined
            }
            "socket_owner" => {
                let owner = run.engine.apidata_node_for_socket(h)?;
                pointer(run, owner)
            }
            "curve_mapping_property" => {
                let property = text(&args, 2)?;
                let field = embedded_curve_field(&args, 3)?;
                let set = args.get(4).map(to_json).transpose()?;
                let value = run.engine.curve_mapping_property(h, field, &property, set.as_ref())?;
                run.touched |= set.is_some();
                HostValue::from_json(&value)
            }
            "preview_field" => {
                let field = text(&args, 2)?;
                if args.len() > 3 {
                    run.engine
                        .apidata_set_preview_field(h, &field, json_arg(&args, 3)?)?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    HostValue::from_json(&run.engine.apidata_preview_field(h, &field)?)
                }
            }
            "system_properties" => HostValue::from_json(&run.engine.apidata_system_props(h)?),
            "file_paths" => HostValue::from_json(&json!(run.engine.apidata_file_paths(
                h,
                boolean(&args, 2),
                boolean(&args, 3),
                boolean(&args, 4)
            )?)),
            "file_path_change" => {
                run.engine
                    .apidata_change_path(h, &text(&args, 2)?, &text(&args, 3)?)?;
                run.touched = true;
                HostValue::Undefined
            }
            "pointcloud_points" => {
                let v = run.engine.value(h)?;
                if v.ty() != "PointCloud" {
                    return Err(ShimError::value("expected a PointCloud"));
                }
                if v.int("totpoint") == 0 {
                    HostValue::array([])
                } else {
                    let (co, radius) =
                        ba_blend::strands::point_cloud_points(run.engine.document(), h.old())
                            .ok_or_else(|| {
                                ShimError::unsupported(format!(
                                    "{}: PointCloud points could not be read",
                                    v.id_name()
                                ))
                            })?;
                    HostValue::from_json(&json!(co.into_iter().zip(radius).collect::<Vec<_>>()))
                }
            }
            "graph_present" => HostValue::Bool(
                run.engine.view_layer().is_ok_and(|active| active == h)
                    || run.apidata_graphs.snapshots.contains_key(&h),
            ),
            "graph_ids" => {
                let ids = run.engine.apidata_graph_ids(h)?;
                handles(run, ids)
            }
            "graph_instances" => graph_instances(run, h)?,
            "graph_updates" => graph_updates(run, h)?,
            "graph_objects" | "context_objects" => {
                let key = if op == "graph_objects" {
                    "depsgraph".to_owned()
                } else {
                    text(&args, 2)?
                };
                let list = run.engine.apidata_context_objects(h, &key)?;
                handles(run, list)
            }
            "graph_update" | "graph_ensure" => {
                let tagged = !run.apidata_graphs.tags.is_empty();
                let previous = run
                    .apidata_graphs
                    .snapshots
                    .get(&h)
                    .map(|cp| cp.doc_generation());
                let revision = run.engine.doc_generation();
                // The graph has already observed these validated rows even
                // though nobody has requested a render snapshot for them.
                let already_observed_rows = op == "graph_ensure" && !tagged
                    && previous == Some(revision) && run.engine.can_defer_mesh_row_evaluation();
                let changed = tagged
                    || previous.is_some_and(|rev| rev != revision)
                    || (run.engine.has_deferred_eval() && !already_observed_rows);
                let mut deferred_rows = false;
                if op == "graph_update" || tagged {
                    run.engine.depsgraph_update()?;
                    run.engine.refresh_compositor_render_layers()?;
                } else {
                    // Asking for an evaluated graph consumes pending edits; it
                    // does not invalidate caches like an explicit update.
                    if previous.is_some() && !changed {
                        return Ok(HostValue::Bool(false));
                    }
                    run.engine.refresh_compositor_render_layers()?;
                    deferred_rows = run.engine.can_defer_mesh_row_evaluation();
                    if !deferred_rows {
                        run.engine.flush_deferred_eval()?;
                    }
                }
                super::animation::evaluate_tagged_actions(run);
                if !deferred_rows {
                    forward_evaluation_warnings(run);
                }
                run.apidata_graphs
                    .snapshots
                    .insert(h, run.engine.checkpoint());
                if tagged {
                    for key in run.engine.apidata_graph_ids(h)? {
                        run.apidata_graphs.tags.remove(&key);
                    }
                }
                HostValue::Bool(changed)
            }
            "exporter_new" => {
                let e = run.engine.apidata_exporter_new(
                    h,
                    &text(&args, 2)?,
                    optional_text(&args, 3).as_deref(),
                )?;
                run.touched = true;
                wrap_record(run, e)
            }
            "exporter_remove" => {
                run.engine
                    .apidata_exporter_remove(h, record_of(run, args.get(2))?)?;
                run.touched = true;
                HostValue::Undefined
            }
            "exporter_move" => {
                run.engine.apidata_exporter_move(
                    h,
                    integer(&args, 2)? as usize,
                    integer(&args, 3)? as usize,
                )?;
                run.touched = true;
                HostValue::Undefined
            }
            "exporter_property" => {
                let name = text(&args, 2)?;
                if args.len() > 3 {
                    run.engine.idprop_set(h, &name, json_arg(&args, 3)?)?;
                    run.touched = true;
                    HostValue::Undefined
                } else if run.engine.idprop_keys(h)?.iter().any(|k| k == &name) {
                    HostValue::from_json(&run.engine.idprop_get(h, &name)?)
                } else {
                    HostValue::Undefined
                }
            }
            "palette_color" => {
                let op = text(&args, 2)?;
                let item = match reference_of(run, args.get(3))? {
                    Some(RnaRef::Record(h)) => Some(h),
                    _ => None,
                };
                let color = run.engine.apidata_palette_color(h, &op, item)?;
                if op != "active" {
                    run.touched = true;
                }
                pointer(run, color)
            }
            "orientation_use" => {
                let index = integer(&args, 2)?.max(0) as usize;
                let set = args.get(3).map(|_| boolean(&args, 3));
                let value = run.engine.apidata_orientation_use(h, index, set)?;
                run.touched |= set.is_some();
                HostValue::Bool(value)
            }
            "orientation" => {
                let (name, custom) = run.engine.apidata_orientation(
                    h,
                    integer(&args, 2)?.max(0) as usize,
                    optional_text(&args, 3).as_deref(),
                )?;
                if args.len() > 3 {
                    run.touched = true;
                }
                HostValue::array([HostValue::from(name), pointer(run, custom)])
            }
            "keying_set_new" => {
                let k = run
                    .engine
                    .apidata_keying_set_new(h, &text(&args, 2)?, &text(&args, 3)?)?;
                run.touched = true;
                wrap_record(run, k)
            }
            "keying_path_new" => {
                let id = record_of(run, args.get(2))?;
                let p = run.engine.apidata_keying_path_new(
                    h,
                    id,
                    &text(&args, 3)?,
                    integer(&args, 4)?,
                    &text(&args, 5)?,
                    &text(&args, 6)?,
                )?;
                run.touched = true;
                pointer(run, p)
            }
            "keying_path_remove" => {
                let p = if args.len() > 2 {
                    Some(record_of(run, args.get(2))?)
                } else {
                    None
                };
                run.engine.apidata_keying_path_remove(h, p)?;
                run.touched = true;
                HostValue::Undefined
            }
            "keying_path_text" => {
                let v = run.engine.value(h)?;
                let bytes = v
                    .block(v.ptr("rna_path"))
                    .map(|b| run.engine.document().payload(b))
                    .unwrap_or_default();
                HostValue::from(
                    String::from_utf8_lossy(bytes.split(|&c| c == 0).next().unwrap_or_default())
                        .into_owned(),
                )
            }
            "node_update" => {
                run.engine.refresh_compositor_render_layers()?;
                run.engine.depsgraph_update()?;
                forward_evaluation_warnings(run);
                HostValue::Undefined
            }
            "image_meta" => image_meta(
                run,
                h,
                &text(&args, 2)?,
                if args.len() > 3 {
                    Some(json_arg(&args, 3)?)
                } else {
                    None
                },
            )?,
            "image_item" => {
                let item = match reference_of(run, args.get(3))? {
                    Some(RnaRef::Record(h)) => Some(h),
                    _ => None,
                };
                let row = run.engine.apidata_image_item(
                    h,
                    &text(&args, 2)?,
                    item,
                    integer(&args, 4)?,
                    &text(&args, 5)?,
                )?;
                run.touched = true;
                pointer(run, row)
            }
            "image_path" => HostValue::from(image_path(run.engine, h, &json_arg(&args, 2)?)?),
            "clip_fps" | "clip_reload" => {
                let v = run.engine.value(h)?;
                let raw = run.engine.apidata_movieclip_filepath(h)?;
                if op == "clip_fps" {
                    if v.int("source") != 2 {
                        HostValue::Number(0.)
                    } else {
                        let path = resolve_caller_media_path(run, raw, "MovieClip.fps")?;
                        HostValue::Number(f64::from(movie_info(&path)?.fps))
                    }
                } else {
                    let path = resolve_caller_media_path(run, raw, "MovieClip.reload")?;
                    let (source, size, frames) = clip_metadata(run, &path)?;
                    run.engine.apidata_clip_meta(h, source, size, frames)?;
                    run.commands.media_reloaded(run.engine, Some(&path));
                    run.touched = true;
                    HostValue::Undefined
                }
            }
            "image_save" | "image_save_render" => {
                save_image(run, h, &op, &args)?;
                HostValue::Undefined
            }
            "image_buffers_free" => {
                run.engine.apidata_image_buffers_free(h)?;
                run.touched = true;
                HostValue::Undefined
            }
            "texture_eval" => {
                let coords: [f32; 3] = serde_json::from_value(json_arg(&args, 2)?)
                    .map_err(|_| ShimError::value("expected three texture coordinates"))?;
                let v = run.engine.value(h)?;
                let t = v.int("type");
                let image = if t == 8 {
                    run.engine
                        .ptr(h, "image")?
                        .map(|image| {
                            render::image_user_pixels(
                                run,
                                image,
                                Some(v.int("iuser.framenr").max(1)),
                                None,
                            )
                        })
                        .transpose()?
                } else {
                    None
                };
                let random = if t == 7 { legacy_random() } else { 0 };
                HostValue::from_json(&json!(run.engine.apidata_texture_eval(
                    h,
                    coords,
                    image.as_deref(),
                    random
                )?))
            }
            "texture_enable_ramp" => {
                let use_ramp = boolean(&args, 2);
                if use_ramp && run.engine.value(h)?.ptr("coba") == 0 {
                    run.engine.set_color_ramp(
                        h,
                        "LINEAR",
                        &[(0., [0., 0., 0., 1.]), (1., [1.; 4])],
                    )?;
                }
                run.engine.set_json(h, "use_color_ramp", json!(use_ramp))?;
                run.touched = true;
                HostValue::Undefined
            }
            "texture_use_ramp" => HostValue::Bool(run.engine.value(h)?.int("flag") & 1 != 0),
            "raw" => run
                .engine
                .apidata_raw(
                    h,
                    &text(&args, 2)?,
                    if args.len() > 3 {
                        run.touched = true;
                        Some(json_arg(&args, 3)?)
                    } else {
                        None
                    },
                )?
                .as_ref()
                .map_or(HostValue::Undefined, HostValue::from_json),
            "owned" => {
                let value = run.engine.apidata_owned_ptr(h, &text(&args, 2)?)?;
                pointer(run, value)
            }
            "pose_apply_action" => {
                let action = run.refs.record(number(&args, 2)?)?;
                run.engine
                    .apply_pose_from_action(h, action, number(&args, 3)? as f32)?;
                run.touched = true;
                HostValue::Undefined
            }
            "pass_active" => {
                let value = run.engine.apidata_pass_active(
                    h,
                    &text(&args, 2)?,
                    if args.len() > 3 {
                        run.touched = true;
                        Some(integer(&args, 3)?)
                    } else {
                        None
                    },
                )?;
                pointer(run, value)
            }
            _ => return Err(ShimError::missing(op)),
        };
        Ok(out)
    })
}

fn legacy_random() -> u32 {
    use std::cell::RefCell;
    thread_local! { static RNG:RefCell<ba_blend::hair::apidata::TextureRng>=RefCell::new(ba_blend::hair::apidata::TextureRng::new()); }
    RNG.with(|r| r.borrow_mut().sample())
}
pub(in crate::native_script_ops) fn read_bounded(p: &Path) -> Rna<Vec<u8>> {
    use std::io::Read;
    const MAX: u64 = 32 << 20;
    let f = std::fs::File::open(p)?;
    if f.metadata()?.len() > MAX {
        return Err(ShimError::range("media file exceeds 32 MiB"));
    }
    let mut bytes = Vec::new();
    f.take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX {
        return Err(ShimError::range("media file exceeds 32 MiB"));
    }
    Ok(bytes)
}
fn load(run: &mut Run<'_>, op: &str, args: &[HostValue]) -> Rna<HostValue> {
    let raw = text(args, 1)?;
    let is_text = op == "text_load";
    let resolved = resolve_caller_media_path(run, &raw, op)?;
    let name = basename_or(
        &raw,
        match op {
            "text_load" => "Text",
            "sound_load" => "Sound",
            _ => "MovieClip",
        },
    );
    let h = if is_text {
        let data = read_bounded(&resolved)?;
        let string = String::from_utf8_lossy(&data);
        let string = string.replace("\r\n", "\n").replace('\0', "");
        run.engine.transaction(|e| {
            let h = e.create_text(&name, &string)?;
            if !boolean(args, 2) {
                e.set_text_filepath(h, &raw)?;
            }
            e.apidata_set_loaded_text(h, boolean(args, 2))?;
            Ok(h)
        })?
    } else if op == "sound_load" {
        let metadata = std::fs::metadata(&resolved).map_err(|e| ShimError::value(e.to_string()))?;
        if !metadata.is_file() {
            return Err(ShimError::value(format!(
                "'{}' is not a sound file",
                resolved.display()
            )));
        }
        let found = boolean(args, 2)
            .then(|| {
                run.engine.items(Kind::Sound).into_iter().find(|&h| {
                    run.engine
                        .get_json(h, "filepath")
                        .is_ok_and(|value| value.as_str() == Some(&raw))
                })
            })
            .flatten();
        if let Some(h) = found {
            h
        } else {
            run.engine.apidata_sound(&name, &raw)?
        }
    } else {
        let found = if boolean(args, 2) {
            run.engine.items(Kind::MovieClip).into_iter().find(|&h| {
                run.engine
                    .apidata_movieclip_filepath(h)
                    .is_ok_and(|p| p == raw)
            })
        } else {
            None
        };
        if let Some(h) = found {
            h
        } else {
            let (source, size, frames) = clip_metadata(run, &resolved)?;
            run.engine.transaction(|e| {
                let h = e.apidata_movieclip(&name, &raw)?;
                e.apidata_clip_meta(h, source, size, frames)?;
                Ok(h)
            })?
        }
    };
    run.touched = true;
    Ok(wrap_record(run, h))
}
pub(super) fn is_movie(p: &Path) -> bool {
    p.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            [
                "mp4", "mov", "m4v", "mkv", "webm", "avi", "mpeg", "mpg", "ts", "mts", "m2ts",
                "wmv", "flv",
            ]
            .iter()
            .any(|x| ext.eq_ignore_ascii_case(x))
        })
}
pub(super) fn movie_info(path: &Path) -> Rna<ba_edit::codec::MovieInfo> {
    ba_edit::codec::movie_info(path)
        .map_err(|err| ShimError::unsupported(format!("{}: {err}", path.display())))
}
fn sequence_digits(path: &str) -> Option<std::ops::Range<usize>> {
    let name = path.rsplit(['/', '\\']).next()?;
    let begin = path.len() - name.len();
    let end = begin + name.rfind('.').unwrap_or(name.len());
    let start = path.as_bytes()[begin..end]
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(begin, |i| begin + i + 1);
    (start < end).then_some(start..end)
}
fn clip_metadata(run: &Run<'_>, path: &Path) -> Rna<(i64, [u32; 2], u32)> {
    if is_movie(path) {
        let info = movie_info(path)?;
        return Ok((2, info.size, info.frames));
    }
    let px = ba_core::dom::media::decode_bounded_image_pixels(&read_bounded(path)?)?;
    let path = path.to_string_lossy();
    let frames = if let Some(digits) = sequence_digits(&path) {
        let start = path[digits.clone()].parse::<u64>().unwrap_or(0);
        let width = digits.len();
        let mut n = 1;
        let parent = Path::new(path.as_ref()).parent();
        while n < 1_048_574 {
            let next = format!(
                "{}{:0width$}{}",
                &path[..digits.start],
                start + u64::from(n),
                &path[digits.end..]
            );
            if Path::new(&next).parent() != parent
                || resolve_caller_media_path(run, &next, "MovieClip image sequence").is_err()
                || !Path::new(&next).is_file()
            {
                break;
            }
            n += 1;
        }
        n
    } else {
        1
    };
    Ok((1, [px.width, px.height], frames))
}
fn frame_path(e: &NativeEngine, h: Handle, o: &Value) -> Rna<String> {
    let v = e.value(h)?;
    let mut path = v.string("r.pic").to_owned();
    let movie = v.int("r.im_format.imtype") == 24;
    let frame = o["frame"].as_i64().unwrap_or_else(|| v.int("r.cfra"));
    let frame = if movie { v.int("r.sfra") } else { frame };
    if path.ends_with('/') || path.ends_with('\\') {
        path.push_str("####");
    }
    if let Some(last) = path.rfind('#') {
        let first = path[..last]
            .rfind(|c| c != '#')
            .map_or(0, |i| i + path[i..].chars().next().unwrap().len_utf8());
        let width = last + 1 - first;
        path.replace_range(first..=last, &format!("{frame:0width$}"));
    } else if !movie {
        path.push_str(&format!("{frame:04}"));
    }
    if movie {
        path.push_str(&format!("-{:04}", v.int("r.efra")));
    }
    if let Some(view) = o["view"].as_str()
        && v.int("r.scemode") & (1 << 21) != 0
    {
        if let Some(v) = v.list("r.views").find(|v| v.string("name") == view) {
            path.push_str(v.string("suffix"));
        }
    }
    let ext = extension(v.int("r.im_format.imtype"));
    if v.int("r.scemode") & 16 != 0 && !path.to_ascii_lowercase().ends_with(ext) {
        path.push_str(ext);
    }
    if let Some(rel) = path.strip_prefix("//") {
        let blend = e.file_path();
        let parent = Path::new(&blend).parent().unwrap_or_else(|| Path::new(""));
        return Ok(parent.join(rel).to_string_lossy().into_owned());
    }
    Ok(path)
}
fn statistics(run: &mut Run<'_>, scene: Handle, layer: Handle) -> Rna<String> {
    if run.engine.apidata_owner_handle(layer)? != scene {
        return Err(ShimError::value("view layer does not belong to this scene"));
    }
    let v = run.engine.value(scene)?;
    let vl = run.engine.value(layer)?;
    let mut selected = 0;
    let mut total = 0;
    let mut n = [0usize; 3];
    for b in vl.list("object_bases") {
        let Some(o) = b.follow("object") else {
            continue;
        };
        total += 1;
        if b.int("flag") & 1 == 0 {
            continue;
        }
        selected += 1;
        let mesh = o.follow("data").filter(|v| v.ty() == "Mesh");
        let faces = mesh.map_or(0, |m| {
            m.field("faces_num")
                .or_else(|| m.field("totpoly"))
                .map_or(0, |f| f.int("").max(0) as usize)
        });
        n[1] += faces;
        if let Ok(m) = run.engine.evaluated_mesh_named(o.id_name()) {
            n[0] += m.positions.len();
            n[2] += m.triangles.len();
        } else if let Some(m) = mesh {
            n[0] += m.int("verts_num").max(0) as usize;
            n[2] += (m.int("corners_num").max(0) as usize).saturating_sub(faces.saturating_mul(2));
        }
    }
    let c = vl
        .follow("active_collection")
        .and_then(|c| c.follow("collection"))
        .map(|c| c.id_name())
        .unwrap_or("Scene Collection");
    let active = vl
        .follow("basact")
        .and_then(|c| c.follow("object"))
        .map(|v| v.id_name())
        .unwrap_or("");
    let fps = (v.int("r.frs_sec").max(1)) as f32 / v.float("r.frs_sec_base").max(0.0001);
    let last = v.int("r.efra");
    let seconds = (last as f32 / fps) as i64;
    let frames = last - (fps * seconds as f32) as i64;
    let warning = format!(
        "{}: Scene.statistics cannot report Blender allocator memory",
        v.id_name()
    );
    if !run.warnings.contains(&warning) {
        run.warnings.push(warning);
    }
    Ok(format!(
        "{c} | {active} | Verts:{} | Faces:{} | Tris:{} | Objects:{selected}/{total} | Duration: {:02}:{:02}+{:02} (Frame {}/{last}) | Memory: unavailable | 5.3.1",
        n[0],
        n[1],
        n[2],
        seconds / 60,
        seconds % 60,
        frames,
        v.int("r.cfra"),
    ))
}
fn graph_instances(run: &mut Run<'_>, layer: Handle) -> Rna<HostValue> {
    let objects = run.engine.apidata_graph_instances(layer)?;
    Ok(HostValue::array(objects.into_iter().map(
        |(h, parent, mat, id, persist, show_self, show_particles)| {
            HostValue::object([
                ("object", wrap_record(run, h)),
                ("parent", pointer(run, parent)),
                ("instance", HostValue::Bool(parent.is_some())),
                ("matrix", HostValue::from_json(&json!(mat))),
                ("persistent_id", HostValue::from_json(&json!(persist))),
                ("random_id", HostValue::Number(id as i32 as f64)),
                ("show_self", HostValue::Bool(show_self)),
                ("show_particles", HostValue::Bool(show_particles)),
            ])
        },
    )))
}
fn graph_updates(run: &mut Run<'_>, layer: Handle) -> Rna<HostValue> {
    let ids = run.engine.apidata_graph_ids(layer)?;
    let before = run
        .apidata_graphs
        .snapshots
        .get(&layer)
        .unwrap_or(&run.clean)
        .document();
    let mut changed = Vec::new();
    for h in ids {
        let current = run.engine.value(h)?;
        let prior = before.get(h.owner()).and_then(|owner| {
            if h.owner() == h.old() {
                Some(owner)
            } else {
                owner.get(h.old())
            }
        });
        let tag = run.apidata_graphs.tags.get(&h).copied();
        let geometry = matches!(
            current.ty(),
            "Mesh" | "Curve" | "Curves" | "MetaBall" | "Lattice" | "PointCloud" | "Volume"
        );
        let shading = matches!(
            current.ty(),
            "Material" | "World" | "Tex" | "Image" | "bNodeTree"
        );
        let transform = current.ty() == "Object"
            && prior.is_none_or(|p| {
                ["loc", "rot", "size", "quat"]
                    .iter()
                    .any(|k| current.field(k).map(|v| v.bytes()) != p.field(k).map(|v| v.bytes()))
            });
        let differs = prior.is_none_or(|p| p.bytes() != current.bytes()) || {
            let file = run.engine.document();
            let pos = file
                .blocks()
                .partition_point(|b| b.start < current.offset());
            let old = file.blocks().get(pos).filter(|b| b.old == h.old());
            old.is_some_and(|b| before.block(b.old).is_none())
        };
        if differs || tag.is_some() {
            let bits = tag.unwrap_or(0);
            changed.push((
                h,
                transform || bits & 1 != 0,
                (differs && geometry) || bits & 2 != 0,
                (differs && shading) || bits & 4 != 0,
            ));
        }
    }
    Ok(HostValue::array(changed.into_iter().map(
        |(h, tr, ge, sh)| {
            HostValue::object([
                ("id", wrap_record(run, h)),
                ("transform", HostValue::Bool(tr)),
                ("geometry", HostValue::Bool(ge)),
                ("shading", HostValue::Bool(sh)),
            ])
        },
    )))
}
fn image_meta(run: &mut Run<'_>, h: Handle, key: &str, set: Option<Value>) -> Rna<HostValue> {
    let v = run.engine.value(h)?;
    if let Some(val) = set {
        match key {
            "resolution" | "file_format" => return Err(ShimError::read_only(key)),
            _ => {
                run.engine.apidata_media_field(h, key, Some(val))?;
            }
        }
        run.touched = true;
        return Ok(HostValue::Undefined);
    }
    let value = match key {
        "has_data" => json!(run.engine.apidata_image_has_data(h)?),
        "depth" | "channels" | "size" | "resolution" => {
            let pixels = if v.ty() == "ImageTile" {
                let owner = run.engine.apidata_owner_handle(h)?;
                render::image_user_pixels(run, owner, None, Some(v.int("tile_number")))
            } else {
                render::image_pixels_for_run(run, h)
            };
            match key {
                "channels" => json!(if pixels.is_ok() { 4 } else { 0 }),
                "depth" => json!(pixels.map_or(0, |p| p.depth)),
                "size" => json!(pixels.map_or([0; 2], |p| [p.width, p.height])),
                _ => json!(pixels.map_or([0.; 2], |p| p.resolution)),
            }
        }
        "file_format" => json!(
            ba_core::dom::media::image_save_format_from_path(Path::new(
                &run.engine.image_filepath(h)?
            ))
            .unwrap_or("PNG")
        ),
        "frame_duration" => json!(if v.int("source") == 3 {
            let path = resolve_caller_media_path(
                run,
                &run.engine.image_filepath(h)?,
                "Image.frame_duration",
            )?;
            movie_info(&path)?.frames
        } else {
            1
        }),
        "filepath_raw" => json!(run.engine.image_filepath(h)?),
        _ => run.engine.apidata_media_field(h, key, None)?,
    };
    Ok(HostValue::from_json(&value))
}
pub(super) fn image_raw_path(
    e: &NativeEngine,
    h: Handle,
    frame: i64,
    tile: Option<i64>,
) -> Rna<String> {
    let v = e.value(h)?;
    let mut path = e.image_filepath(h)?;
    if v.int("source") == 2 {
        if let Some(range) = sequence_digits(&path) {
            let width = range.len();
            path.replace_range(range, &format!("{frame:0width$}"));
        }
    } else if v.int("source") == 6 {
        let tile = tile
            .filter(|&n| n >= 1001)
            .or_else(|| v.follow("tiles.first").map(|t| t.int("tile_number")))
            .unwrap_or(1001);
        path = path.replace("<UDIM>", &tile.to_string()).replace(
            "<UVTILE>",
            &format!("u{}_v{}", (tile - 1001) % 10 + 1, (tile - 1001) / 10 + 1),
        );
        if path == e.image_filepath(h)?
            && let Some(range) = sequence_digits(&path)
            && range.len() == 4
            && path[range.clone()]
                .parse::<u32>()
                .is_ok_and(|n| (1001..=2000).contains(&n))
        {
            path.replace_range(range, &tile.to_string());
        }
    }
    Ok(path)
}
fn image_path(e: &NativeEngine, h: Handle, user: &Value) -> Rna<String> {
    let v = e.value(h)?;
    let frame = user["frame_current"]
        .as_i64()
        .unwrap_or_else(|| v.int("lastframe").max(1));
    let mut path = image_raw_path(e, h, frame, user["tile"].as_i64())?;
    if let Some(p) = path.strip_prefix("//") {
        let f = e.file_path();
        path = Path::new(&f)
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(p)
            .to_string_lossy()
            .into_owned();
    }
    Ok(path)
}
fn texture_preview(run: &mut Run<'_>, h: Handle) -> Rna<()> {
    let v = run.engine.value(h)?;
    let ty = v.int("type");
    let ramp = v.int("flag") & 1 != 0;
    let image = if ty == 8 {
        run.engine
            .ptr(h, "image")?
            .map(|image| {
                render::image_user_pixels(run, image, Some(v.int("iuser.framenr").max(1)), None)
            })
            .transpose()?
    } else {
        None
    };
    let has_rgb = ramp
        || matches!(ty, 4 | 8)
        || ty == 1 && v.int("stype") == 1
        || ty == 12 && v.int("vn_coltype") != 0;
    let view = crate::native_assets_ops::image::display_view(
        run.engine.value(run.engine.active_scene()?)?,
        v.id_name(),
    )
    .map_err(|err| ShimError::value(err.message))?;
    let mut pixels = Vec::with_capacity(128 * 128 * 4);
    for y in 0..128 {
        for x in 0..128 {
            let mut rgba = run.engine.apidata_texture_eval(
                h,
                [x as f32 / 64. - 1., y as f32 / 64. - 1., 0.],
                image.as_deref(),
                if ty == 7 { legacy_random() } else { 0 },
            )?;
            if !has_rgb {
                let intensity = rgba[3];
                rgba[..3].fill(intensity);
            }
            rgba[3] = 1.;
            pixels.extend(rgba);
        }
    }
    view.apply_rgba(&mut pixels, false);
    let bytes: Vec<_> = pixels
        .into_iter()
        .map(|p| (p.clamp(0., 1.) * 255.).round() as u8)
        .collect();
    run.engine.apidata_store_asset_preview(h, &bytes)
}
fn udim_output(path: &str, tile: i64) -> Option<String> {
    if path.contains("<UDIM>") || path.contains("<UVTILE>") {
        return Some(path.replace("<UDIM>", &tile.to_string()).replace(
            "<UVTILE>",
            &format!("u{}_v{}", (tile - 1001) % 10 + 1, (tile - 1001) / 10 + 1),
        ));
    }
    let mut out = path.to_owned();
    let digits = sequence_digits(path)?;
    if digits.len() != 4
        || !path[digits.clone()]
            .parse::<u32>()
            .is_ok_and(|n| (1001..=2000).contains(&n))
    {
        return None;
    }
    out.replace_range(digits, &tile.to_string());
    Some(out)
}
fn save_image(run: &mut Run<'_>, h: Handle, op: &str, args: &[HostValue]) -> Rna<()> {
    use ba_core::dom::media::{encode_image_pixels, image_save_format_from_path};
    let render = op == "image_save_render";
    let original = run.engine.image_filepath(h)?;
    let raw = optional_text(args, 2)
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| original.clone());
    let absolute = crate::expand_path(&raw, &run.engine.file_path())
        .map_err(|err| ShimError::value(err.message))?;
    let path = Path::new(&absolute);
    let scene = if render {
        Some(match reference_of(run, args.get(3))? {
            Some(RnaRef::Record(s)) => s,
            _ => run.engine.active_scene()?,
        })
    } else {
        None
    };
    let render_format = scene
        .map(|scene| {
            run.engine
                .get_json(scene, "render.image_settings.file_format")
        })
        .transpose()?
        .and_then(|format| format.as_str().map(str::to_owned));
    let explicit = optional_text(args, 4);
    let fmt = render_format
        .as_deref()
        .or(explicit.as_deref())
        .or_else(|| image_save_format_from_path(path))
        .ok_or_else(|| ShimError::value("unknown image format"))?;
    let v = run.engine.value(h)?;
    let tiled = v.int("source") == 6;
    let save_copy = render || boolean(args, 6);
    if !save_copy {
        run.engine.apidata_check_image_writable(h)?;
    }
    let quality = args.get(5).and_then(|a| match a {
        HostValue::Number(n) if *n > 0. => Some(n.clamp(1., 100.) as u8),
        _ => None,
    });
    let mut outputs = Vec::new();
    for tile in v
        .list("tiles")
        .map(|t| Some(t.int("tile_number")))
        .take(if tiled { usize::MAX } else { 0 })
        .chain((!tiled).then_some(None))
    {
        let dest = if let Some(tile) = tile {
            udim_output(&absolute, tile)
                .ok_or_else(|| {
                    ShimError::value("saving a tiled image requires a UDIM/UVTILE path")
                })?
                .into()
        } else {
            path.to_path_buf()
        };
        let pixels = render::image_user_pixels(run, h, None, tile)?;
        let bytes = if let Some(scene) = scene {
            let source = v.string("colorspace_settings.name");
            let linear = source.starts_with("Linear") || pixels.depth > 32;
            let associated = v.int("alpha_mode") == 1;
            crate::native_assets_ops::image::encode_as_render(
                run.engine.value(scene)?,
                v.id_name(),
                std::sync::Arc::unwrap_or_clone(pixels),
                linear,
                associated,
                matches!(source, "Non-Color" | "Raw"),
                fmt,
                quality,
            )
            .map_err(|err| ShimError::value(err.message))?
        } else if fmt == "JPEG" && quality.is_some() {
            crate::native_assets_ops::image::encode_jpeg(&pixels, quality.unwrap())
                .map_err(ShimError::value)?
        } else {
            encode_image_pixels(fmt, &pixels)?
        };
        outputs.push(Output::bytes(dest, bytes));
    }
    let jail = std::sync::Arc::clone(&run.jail);
    let mut fs = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
    for output in &mut outputs {
        output.path = fs
            .destination(&output.path)
            .map_err(|err| ShimError::value(err.message))?;
    }
    fs.publish(outputs)
        .map_err(|err| ShimError::value(err.message))?;
    if !save_copy {
        if tiled {
            run.engine.set_image_filepath(h, &raw)?;
            run.engine.apidata_finish_tile_save(h)?;
        }
        run.engine.image_clear_dirty(h, false);
        run.touched = true;
    }
    Ok(())
}
