//! The shape builders share the native geometry kernels. Publishing a shape writes
//! only its target Mesh in the live DOM, never a second stage or a temporary blend.
use super::{rna, scope::{Run, with_run}};
use ba_core::dom::{Handle, Kind};
use ba_native_script::{Geometry, ShapeInput, Transform};
use ba_protocol::{CommandError, ErrorCode};
use psychoscript::{CompiledModule, HostFunction, HostValue};
use serde_json::{Value, json};

// Use an accessor so scripts that only use bpy never allocate shape helpers.
pub(super) const BIND: &str = concat!(
    "if (__baku_shape_host !== undefined) { ",
    "const host = __baku_shape_host, api = ba, bpy = __ba_bpy.default, load = __baku_shape_factory; ",
    "const requireNative = name => { throw new TypeError(name + ' is not implemented by the daemon'); }; ",
    "let sdk; const shape = () => (sdk ??= load()(bpy, api, host)).api; ",
    "Object.defineProperty(globalThis,'__baku_finish_shape',{value:saved=>{ if(saved) shape(); sdk?.finish(saved); }}); ",
    "for (const [group,key] of [['session','save'],['export','glb']]) { ",
    "const fn = api[group]?.[key]; if (typeof fn === 'function') api[group][key] = (...args) => { sdk?.finish(); return fn(...args); }; ",
    "} ",
    "const expose = key => ({enumerable:true, configurable:true, get:() => key === 'shape' ? shape() : shape()[key]}); ",
    "for (const key of ['shape','mat','studio']) Object.defineProperty(api,key,expose(key)); ",
    "Object.defineProperty(globalThis,'shape',expose('shape')); ",
    "let bridge; const bridged = path => ({enumerable:true,configurable:true,get:()=>",
    "(bridge ??= __baku_native_compat()(bpy, api))[path] ?? requireNative('ba.'+path)}); ",
    "for (const path of __baku_native_aliases) { ",
    "const [group, name] = path.split('.'); ",
    "if (name === undefined) { if (!(group in api)) Object.defineProperty(api,group,bridged(path)); } ",
    "else { api[group] ??= {}; if (!(name in api[group])) Object.defineProperty(api[group],name,bridged(path)); } ",
    "} ",
    "}"
);

pub(super) fn api_names() -> &'static Value {
    static NAMES: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| serde_json::from_str(ba_native_script::API_NAMES)
        .expect("valid native API inventory"))
}

/// Install only absent native spelling variants, not another copy of the command tree.
pub(super) fn native_aliases(commands: &[String]) -> HostValue {
    let mut absent = Vec::new();
    for (name, children) in api_names()["ba"].as_object().expect("native command groups") {
        if matches!(name.as_str(), "mat" | "studio" | "bulk") {
            continue;
        }
        if let Some(children) = children.as_array() {
            for child in children.iter().filter_map(Value::as_str) {
                let path = format!("{name}.{child}");
                if commands.binary_search(&path).is_err() {
                    absent.push(Some(path.into()));
                }
            }
        } else if commands.binary_search(name).is_err() {
            absent.push(Some(name.as_str().into()));
        }
    }
    HostValue::Array(absent)
}

pub(super) fn native_operator() -> HostValue {
    HostValue::Function(HostFunction::new(|args, _| {
        let known = args.first().and_then(HostValue::to_json).is_some_and(|id| {
            id.as_str().and_then(|id| id.split_once('.')).is_some_and(|(group, name)| {
                api_names()["ops"][group].as_array().is_some_and(|ops| {
                    ops.iter().any(|op| op.as_str() == Some(name))
                })
            })
        });
        Ok(known.into())
    }))
}

/// The native stage's calls without a session command: decoded at a run's first use.
pub(super) fn compat() -> HostValue {
    static MODULE: std::sync::LazyLock<Result<CompiledModule, String>> =
        std::sync::LazyLock::new(|| {
            CompiledModule::from_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/native_compat.psbc")))
                .map_err(|error| error.to_string())
        });
    HostValue::Function(HostFunction::direct(|ctx, _| {
        let module = MODULE.as_ref().map_err(|error| ctx.error(error))?;
        ctx.eval_compiled(module)
    }))
}

pub(super) fn factory() -> HostValue {
    static MODULE: std::sync::LazyLock<Result<CompiledModule, String>> =
        std::sync::LazyLock::new(|| {
            CompiledModule::from_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/shape.psbc")))
                .map_err(|error| error.to_string())
        });
    HostValue::Function(HostFunction::direct(|ctx, _| {
        let module = MODULE.as_ref().map_err(|error| ctx.error(error))?;
        ctx.eval_compiled(module)
    }))
}

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::ValidationError, message)
}

fn input(run: &Run<'_>, object: Handle) -> anyhow::Result<Option<ShapeInput>> {
    let engine = &*run.engine;
    let Some(data) = engine.ptr(object, "data")? else { return Ok(None); };
    if engine.kind(data)? != Kind::Mesh {
        return Ok(None);
    }
    let name = engine.value(object)?.id_name().to_owned();
    let mesh = engine.mesh_geometry(data)?;
    let mut indices = Vec::with_capacity(mesh.face_offsets.len().saturating_sub(1));
    let mut tris = Vec::new();
    for offsets in mesh.face_offsets.windows(2) {
        let corners = &mesh.corner_verts[offsets[0] as usize..offsets[1] as usize];
        if let &[a, b, c] = corners {
            indices.push([a as u32, b as u32, c as u32]);
        } else {
            ba_blend::triangulate::triangles(corners.len(), |i| mesh.positions[corners[i] as usize], &mut tris)?;
            indices.extend(tris.iter().map(|tri| tri.map(|i| corners[i] as u32)));
        }
    }
    let cols = match run.shape_pending_pose.get(&object) {
        Some(&matrix) => matrix,
        None => serde_json::from_value(engine.get_json(object, "matrix_world")?)?,
    };
    let matrix = glam::Mat4::from_cols_array(&cols);
    let mut positions = mesh.positions;
    if matrix != glam::Mat4::IDENTITY {
        for point in &mut positions {
            *point = matrix.transform_point3((*point).into()).to_array();
        }
    }
    if matrix.determinant() < 0. {
        for face in &mut indices {
            face.swap(1, 2);
        }
    }
    let obj = engine.value(object)?;
    let material = engine.material_slots(object)?.first().and_then(|slot| *slot)
        .and_then(|material| engine.value(material).ok())
        .map(|material| material.id_name().to_owned());
    let metadata = json!({
        "name": name,
        "type": "MESH",
        "linked": obj.int("restrictflag") & 4 == 0,
        "studioRig": engine.idprop_get(object,"_baku_studio_rig").ok() == Some(json!(true)),
        "isDecal": engine.idprop_get(object,"_baku_decal").ok() == Some(json!(true)),
        "isCloth": engine.idprop_get(object,"_baku_cloth").ok() == Some(json!(true)),
        "material": material,
    });
    Ok(Some(ShapeInput { name, geometry: Geometry { positions, indices }, transform: Transform::default(), metadata }))
}

fn commit(run: &mut Run<'_>, params: &Value) -> Result<Value, CommandError> {
    let name = params["name"].as_str().ok_or_else(|| invalid("error[BA201]: supply a part name"))?;
    let (mesh, uv) = run.shapes.mesh(&params["id"], true).map_err(|e| invalid(e.to_string()))?;
    let geom = ba_native_script::blender_mesh(mesh.positions.clone(),&mesh.indices,uv.to_vec());
    let (name, object, replaced) = run.engine.transaction(|engine| {
        let (object, replaced) = ba_native_script::publish_mesh(engine,name,&geom,params["replace"] == true)?;
        Ok((engine.value(object)?.id_name().to_owned(), object, replaced))
    }).map_err(rna::shim_command_error)?;
    run.shape_pending_pose.remove(&object);
    run.wrote = true;
    run.touched = true;
    Ok(json!({"object":name,"replaced":replaced}))
}

fn bind_skin(run: &mut Run<'_>, params: &Value, weights: &Value) -> Result<(), CommandError> {
    let rig = params["rig"].as_str().ok_or_else(|| invalid("missing skin armature"))?;
    let part = params["opts"]["part"].as_str().ok_or_else(|| invalid("missing skinned part"))?;
    let mut groups: Vec<_> = weights["groups"].as_array().into_iter().flatten().filter_map(Value::as_str)
        .map(|name| (name.to_owned(), Vec::new(), Vec::new())).collect();
    for (index, row) in weights["weights"].as_array().into_iter().flatten().enumerate() {
        for weight in row.as_array().into_iter().flatten() {
            let group = weight[0].as_u64().ok_or_else(|| invalid("invalid skin group"))? as usize;
            let entry = groups.get_mut(group).ok_or_else(|| invalid("invalid skin group index"))?;
            entry.1.push(i32::try_from(index).map_err(|_| invalid("too many skin vertices"))?);
            entry.2.push(weight[1].as_f64().ok_or_else(|| invalid("invalid skin weight"))? as f32);
        }
    }
    run.engine.transaction(|engine| {
        let object = engine.find(Kind::Object, part)?;
        let armature = engine.find(Kind::Object, rig)?;
        let data = engine.ptr(object, "data")?.ok_or_else(|| ba_core::dom::ShimError::invalid("skinned object has no mesh"))?;
        if engine.value(data)?.int("id.us") > 1 {
            let copy = engine.copy_id(data)?;
            engine.set_ptr(object,"data",Some(copy))?;
        }
        engine.mesh_clear_vertex_groups(object)?;
        engine.vertex_groups_assign_batch(object,&groups)?;
        let modifier = engine.collection_items(object,"modifiers")?.into_iter()
            .find(|&modifier| engine.value(modifier).is_ok_and(|m| m.ty() == "ArmatureModifierData" && m.string("modifier.name") == "Armature"));
        let modifier = match modifier {
            Some(modifier) => modifier,
            None => engine.create_modifier(object,"ARMATURE","Armature")?,
        };
        engine.set_ptr(modifier,"object",Some(armature))
    }).map_err(rna::shim_command_error)?;
    run.wrote = true;
    run.touched = true;
    Ok(())
}

fn simulate(run: &mut Run<'_>, kind: &str, params: &Value) -> Result<Value, CommandError> {
    let opts = &params["opts"];
    let mut inputs = Vec::new();
    let mut wanted = std::collections::HashSet::new();
    if kind == "rigid" {
        wanted.extend(opts["bodies"].as_array().into_iter().flatten()
            .filter_map(|body| body["name"].as_str().or_else(|| body["target"].as_str())));
    } else {
        wanted.extend(opts["colliders"].as_array().into_iter().flatten().filter_map(Value::as_str));
        let primary = if kind == "cloth" {
            opts["target"].as_str().or_else(|| opts["object"].as_str()).or_else(|| opts["cloth"].as_str())
        } else {
            Some(opts["name"].as_str().unwrap_or("Fluid"))
        };
        wanted.extend(primary);
    }
    if kind == "cloth" && !opts["colliders"].is_array() {
        for object in run.engine.items(Kind::Object) {
            if let Some(mesh) = input(run,object).map_err(|error| invalid(error.to_string()))? {
                inputs.push(mesh);
            }
        }
    } else {
        for name in wanted {
            if let Ok(object) = run.engine.find(Kind::Object,name)
                && let Some(mesh) = input(run,object).map_err(|error| invalid(error.to_string()))?
            {
                inputs.push(mesh);
            }
        }
    }
    let simulated = {
        let _slot = crate::handlers::gpu::solver_slot(run.config)?;
        ba_native_script::ShapeArena::simulate(params,inputs,&||run.cancelled())
    };
    if run.cancelled() {
        return Err(CommandError::new(ErrorCode::JobCancelled,"shape simulation cancelled"));
    }
    let (mut result, meshes) = simulated.map_err(|error| invalid(error.to_string()))?;
    if meshes.is_empty() {
        return Ok(result);
    }
    run.engine.transaction(|engine| {
        for (name, Geometry { positions, indices }) in meshes {
            if kind == "fluid" {
                let geom = ba_native_script::blender_mesh(positions,&indices,Vec::new());
                let replace = engine.find(Kind::Object,&name).ok()
                    .and_then(|object| engine.ptr(object,"data").ok().flatten())
                    .is_some_and(|mesh| engine.kind(mesh) == Ok(Kind::Mesh));
                let (object, _) = ba_native_script::publish_mesh(engine,&name,&geom,replace)?;
                result["object"] = json!(engine.value(object)?.id_name());
            } else {
                let object = engine.find(Kind::Object,&name)?;
                let mut mesh = engine.ptr(object,"data")?.ok_or_else(|| ba_core::dom::ShimError::invalid("simulation target has no mesh"))?;
                if engine.value(mesh)?.int("id.us") > 1 {
                    mesh = engine.copy_id(mesh)?;
                    engine.set_ptr(object,"data",Some(mesh))?;
                }
                if kind == "cloth" {
                    let matrix: [f32;16] = serde_json::from_value(engine.get_json(object,"matrix_world")?)
                        .map_err(|error| ba_core::dom::ShimError::invalid(error.to_string()))?;
                    if glam::Mat4::from_cols_array(&matrix).determinant() < 0. {
                        engine.api_mesh_flip(mesh,None)?;
                    }
                }
                engine.foreach_set_floats(mesh,"vertices","co",positions.as_flattened())?;
                engine.set_json(object,"matrix_world",json!(glam::Mat4::IDENTITY.to_cols_array()))?;
            }
        }
        Ok(())
    }).map_err(rna::shim_command_error)?;
    run.touched = true;
    run.wrote = true;
    Ok(result)
}

fn kernel(run: &mut Run<'_>, params: &Value) -> Result<Value, CommandError> {
    let kind = params["kind"].as_str().unwrap_or("");
    match kind {
        "commit" => return commit(run, params),
        "cloth" | "fluid" | "rigid" => return simulate(run,kind,params),
        "remember_pose" => {
            let object = run.engine.find(Kind::Object, params["name"].as_str().unwrap_or(""))
                .map_err(rna::shim_command_error)?;
            if let std::collections::hash_map::Entry::Vacant(entry) = run.shape_pending_pose.entry(object) {
                let matrix = run.engine.get_json(object,"matrix_world")
                    .map_err(rna::shim_command_error)?;
                entry.insert(serde_json::from_value(matrix).map_err(|error| invalid(error.to_string()))?);
            }
            return Ok(Value::Null);
        }
        "flush_poses" => {
            run.shape_pending_pose.clear();
            return Ok(Value::Null);
        }
        "presentation_remember" => {
            run.shape_pending_presentation = params.get("pending").filter(|value| !value.is_null()).cloned();
            return Ok(Value::Null);
        }
        "presentation_take" => return Ok(run.shape_pending_presentation.take().unwrap_or(Value::Null)),
        "import" => {
            let mut options = params["opts"].clone();
            let path = options["path"].as_str().ok_or_else(|| invalid("shape.import requires a file path"))?;
            let path = run.jail.resolve("read",path,false).map_err(invalid)?;
            options["path"] = json!(path);
            let root = run.policy.root.as_deref().filter(|root| path.starts_with(root)).or_else(|| path.parent());
            let result = ba_native_script::import_into(run.engine,root,&options)
                .map_err(|error| invalid(format!("{error:#}")))?;
            run.wrote = true;
            run.touched = true;
            return Ok(result);
        }
        "smooth" => {
            let name = params["name"].as_str().ok_or_else(|| invalid("missing name"))?;
            run.engine.mesh_set_smooth(name, params["value"] == true).map_err(rna::shim_command_error)?;
            run.wrote = true;
            run.touched = true;
            return Ok(Value::Null);
        }
        _ => {}
    }
    let mut inputs = Vec::new();
    let mut borrow = |name: &str| -> Result<(), CommandError> {
        if let Ok(object) = run.engine.find(Kind::Object, name)
            && let Some(mesh) = input(run, object).map_err(|e| invalid(e.to_string()))?
        {
            inputs.push(mesh);
        }
        Ok(())
    };
    match kind {
        "from_object" | "obj_bounds" => borrow(params["name"].as_str().unwrap_or(""))?,
        "obj_bounds_many" => {
            for name in params["names"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                borrow(name)?;
            }
        }
        "bounds" | "qa" | "exact_overlaps" | "surfaces" => {
            for object in run.engine.items(Kind::Object) {
                if let Some(mesh) = input(run,object).map_err(|e| invalid(e.to_string()))? {
                    inputs.push(mesh);
                }
            }
        }
        "clearance" | "exact_clearance" => {
            borrow(params["a"].as_str().unwrap_or(""))?;
            borrow(params["b"].as_str().unwrap_or(""))?;
        }
        "compare" => {
            borrow(params["opts"]["a"].as_str().unwrap_or(""))?;
            borrow(params["opts"]["b"].as_str().unwrap_or(""))?;
        }
        "skin" => borrow(params["opts"]["part"].as_str().unwrap_or(""))?,
        _ => {}
    }
    if kind == "png_size" {
        let path = params["path"].as_str().ok_or_else(|| invalid("missing image path"))?;
        let data = run.jail.read_bytes("read_bytes", path, 0, Some(24), run.max_array_length, run.max_heap_bytes)?;
        let png = data.as_slice();
        if png.len() != 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
            return Err(invalid(format!("error[BA105]: '{path}' is truncated or not a valid PNG image")));
        }
        let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
        let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
        if width == 0 || height == 0 {
            return Err(invalid(format!("error[BA105]: '{path}' has zero dimensions")));
        }
        return Ok(json!({"width":width,"height":height}));
    }
    let metadata = if kind == "qa" {
        let lights = run.engine.document().objects()
            .filter(|object| object.ty == ba_blend::scene::ObjectType::Light && !object.hide_render)
            .map(|_| json!({"type":"LIGHT"})).collect::<Vec<_>>();
        // The QA kernel recognizes a sky node without needing the rest of its shader tree.
        let sky = run.engine.document().ids("WO").any(|world| world.follow("nodetree")
            .is_some_and(|tree| tree.list("nodes").any(|node| node.string("idname") == "ShaderNodeTexSky")));
        json!({"objects":lights,"worlds":if sky { json!([{"tree":{"nodes":[{"type":"ShaderNodeTexSky"}]}}]) } else { Value::Null }})
    } else {
        Value::Null
    };
    let result = run.shapes.evaluate(params, inputs, metadata).map_err(|e| invalid(e.to_string()))?;
    if kind == "skin" {
        bind_skin(run,params,&result)?;
    }
    Ok(result)
}

pub(super) fn function() -> HostValue {
    HostValue::Function(HostFunction::new(|args, _| {
        let params = args.first().and_then(HostValue::to_json).ok_or_else(|| {
            HostValue::from(psychoscript::Failure::new("TypeError", "shape expects an operation object"))
        })?;
        match with_run(|run| {
            if run.cancelled() {
                return Err(CommandError::new(ErrorCode::JobCancelled, "shape operation cancelled"));
            }
            kernel(run, &params)
        }) {
            Some(Ok(value)) => Ok(HostValue::from_json(&value)),
            Some(Err(error)) if error.code == ErrorCode::JobCancelled => Err(HostValue::Interrupt),
            Some(Err(error)) => Err(psychoscript::Failure::new("TypeError", error.message).into()),
            None => Err(psychoscript::Failure::new("TypeError", "shape has no active document").into()),
        }
    }))
}
