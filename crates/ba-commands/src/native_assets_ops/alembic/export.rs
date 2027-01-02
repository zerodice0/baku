use super::{Attribute, Geometry, Scope, Values, number};
use crate::native_assets_ops::{
    NativeContext, elapsed_ms, failed,
    files::{Output, Payload, stage_beside},
    flag, invalid,
    scene::{self, Selection},
};
use ba_alembic::{Curves, Encoder, ExportNode, Mesh, Points, Sampling, UserProperty, UserValue};
use ba_blend::mesh::{self, AttributeValues, CustomNormals, MeshDomain};
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use ba_protocol::CommandError;
use glam::{DMat4, DVec3, Mat4, Vec3};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Seek, Write},
    path::PathBuf,
    time::Instant,
};

struct Options {
    span: (i32, i32),
    xsamples: usize,
    gsamples: usize,
    open: f64,
    close: f64,
    scale: f64,
    render: bool,
    flatten: bool,
    visible: bool,
    uv: bool,
    pack: bool,
    normals: bool,
    colors: bool,
    face_sets: bool,
    subdiv: bool,
    apply_subdiv: bool,
    curves_as_mesh: bool,
    triangulate: bool,
    hair: bool,
    particles: bool,
    collection: Option<String>,
    orcos: bool,
    instancing: bool,
    custom_properties: bool,
    quad_method: &'static str,
    ngon_method: &'static str,
}
impl Options {
    fn read(engine: &NativeEngine, p: &Value) -> Result<Self, CommandError> {
        let sc = engine.active_scene()?;
        let bound = |key, alias, default| {
            let default = engine
                .get_json(sc, alias)
                .ok()
                .and_then(|p| p.as_i64())
                .unwrap_or(default);
            match p.get(key).or_else(|| p.get(alias)) {
                Some(v) => v
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| {
                        invalid(format!("Invalid Alembic {key}"), "Pass an integer frame.")
                    }),
                None => Ok(default as i32),
            }
        };
        let span = if !flag(p, "export_animations", true)? {
            if ["start", "end", "frame_start", "frame_end"]
                .iter()
                .any(|k| p.get(*k).is_some())
            {
                return Err(invalid(
                    "Alembic frame range needs export_animations",
                    "Drop the bounds to export a single frame.",
                ));
            }
            (engine.frame(), engine.frame())
        } else {
            (
                bound("start", "frame_start", 1)?,
                bound("end", "frame_end", 250)?,
            )
        };
        let amount = |k| -> Result<usize, CommandError> {
            p.get(k).map_or(Ok(1), |v| {
                v.as_u64()
                    .filter(|v| (1..=128).contains(v))
                    .map(|v| v as usize)
                    .ok_or_else(|| {
                        invalid(
                            format!("Invalid Alembic {k}"),
                            "Use an integer from 1 through 128.",
                        )
                    })
            })
        };
        let open = number(p, "sh_open", 0., -1., 1.)?;
        let close = number(p, "sh_close", 1., -1., 1.)?;
        let xsamples = amount("xsamples")?;
        let gsamples = amount("gsamples")?;
        if span.0 > span.1
            || close < open
            || (xsamples.max(gsamples) > 1 && close == open)
            || (i64::from(span.1) - i64::from(span.0) + 1) * xsamples.max(gsamples) as i64
                > (1 << 19)
        {
            return Err(invalid(
                "Invalid Alembic frame, shutter or sample range",
                "Use ascending bounds and at most 524288 samples.",
            ));
        }
        let render = match p
            .get("evaluation_mode")
            .and_then(Value::as_str)
            .unwrap_or("RENDER")
        {
            "RENDER" => true,
            "VIEWPORT" => false,
            _ => {
                return Err(invalid(
                    "Invalid Alembic evaluation_mode",
                    "Use RENDER or VIEWPORT.",
                ));
            }
        };
        Ok(Self {
            span,
            xsamples,
            gsamples,
            open,
            close,
            scale: number(p, "global_scale", 1., 0.0001, 1000.)?,
            render,
            flatten: flag(p, "flatten", false)?,
            visible: flag(
                p,
                "visible_objects_only",
                flag(p, "visible_objects", false)?,
            )?,
            uv: flag(p, "uvs", true)?,
            pack: flag(p, "packuv", true)?,
            normals: flag(p, "normals", true)?,
            colors: flag(p, "vcolors", false)?,
            face_sets: flag(p, "face_sets", false)?,
            subdiv: flag(p, "subdiv_schema", false)?,
            apply_subdiv: flag(p, "apply_subdiv", false)?,
            curves_as_mesh: flag(p, "curves_as_mesh", false)?,
            triangulate: flag(p, "triangulate", false)?,
            hair: flag(p, "export_hair", true)?,
            particles: flag(p, "export_particles", true)?,
            collection: p
                .get("collection")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
            orcos: flag(p, "orcos", true)?,
            instancing: flag(p, "use_instancing", true)?,
            custom_properties: flag(p, "export_custom_properties", true)?,
            quad_method: choice(p, "quad_method", &["SHORTEST_DIAGONAL", "BEAUTY", "FIXED", "FIXED_ALTERNATE", "LONGEST_DIAGONAL"])?,
            ngon_method: choice(p, "ngon_method", &["BEAUTY", "CLIP"])?,
        })
    }
    fn eval_frames(&self) -> (BTreeMap<Time, (bool, bool)>, Vec<f64>, Vec<f64>) {
        let offsets = |n| {
            (0..n)
                .map(|i| self.open + (self.close - self.open) * i as f64 / n as f64)
                .collect::<Vec<_>>()
        };
        let x = offsets(self.xsamples);
        let g = offsets(self.gsamples);
        let mut out = BTreeMap::<Time, (bool, bool)>::new();
        for frame in self.span.0..=self.span.1 {
            for &t in &x {
                out.entry(Time(f64::from(frame) + t)).or_default().0 = true;
            }
            for &t in &g {
                out.entry(Time(f64::from(frame) + t)).or_default().1 = true;
            }
        }
        (out, x, g)
    }
}
/// The first of `options` when the parameter is absent.
fn choice(p: &Value, key: &str, options: &[&'static str]) -> Result<&'static str, CommandError> {
    let Some(value) = p.get(key) else {
        return Ok(options[0]);
    };
    options
        .iter()
        .find(|&&option| value.as_str() == Some(option))
        .copied()
        .ok_or_else(|| invalid(format!("Invalid Alembic {key}"), format!("Use one of {options:?}.")))
}
#[derive(Clone, Copy)]
struct Time(f64);
impl PartialEq for Time {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Time {}
impl PartialOrd for Time {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Time {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

pub(in super::super) fn export(
    ctx: &mut NativeContext<'_>,
    path: PathBuf,
    params: &Value,
    selection: &Selection,
) -> Result<Value, CommandError> {
    let started = Instant::now();
    let options = Options::read(ctx.engine, params)?;
    let fps = crate::native_assets_ops::animation::fps(ctx.engine)?;
    let wanted = scene::wanted(ctx.engine, selection)?;
    let (frames, x_times, g_times) = options.eval_frames();
    let write_failed = |e: &dyn std::fmt::Display| failed(format!("Could not write Alembic '{}': {e}", path.display()));
    // Geometry goes to the staged file frame by frame.
    let staged = stage_beside(&path)?;
    let file = std::fs::File::create(&staged).map_err(|e| write_failed(&e))?;
    let out = std::io::BufWriter::with_capacity(1 << 20, file);
    let mut encoder = Encoder::new(out, options.pack).map_err(|e| write_failed(&e))?;
    let extract = ba_core::dom::file_phase("alembic.extract_with_samples");
    ctx.engine.prepare_polygon_export()?;
    let checkpoint = ctx.engine.checkpoint();
    let collected = collect(ctx.engine, &options, &frames, wanted.as_ref(), &mut encoder);
    drop(extract);
    let restored = if ctx.engine.changed_since(&checkpoint) {
        ctx.engine.restore(&checkpoint)
    } else {
        Ok(())
    };
    let (nodes, warnings) = collected?;
    restored?;
    let objects: Vec<_> = nodes.iter().map(|n| n.name.clone()).collect();
    let sampling = |offsets: Vec<f64>| Sampling {
        cycle: 1. / fps,
        times: offsets
            .into_iter()
            .map(|o| (f64::from(options.span.0) + o) / fps)
            .collect(),
    };
    let encode = ba_core::dom::file_phase("alembic.encode_finish");
    let (_, len) = encoder
        .finish(nodes, sampling(x_times), sampling(g_times))
        .map_err(|e| write_failed(&e))?;
    drop(encode);
    let _publish = ba_core::dom::file_phase("alembic.publish");
    ctx.files
        .publish(vec![Output { path: path.clone(), data: Payload::Staged(staged) }])?;
    Ok(
        json!({"path":path,"format":"ALEMBIC","bytes":len,"objects":objects,"warnings":warnings,"apply_modifiers":true,"elapsed_ms":elapsed_ms(started)}),
    )
}
/// One object to write: the object itself, or a member of a collection instance.
struct Entry {
    object: Handle,
    parent: Option<usize>,
    /// Instancer index and object to instancer space, even when its parent isn't exported.
    dupli: Option<(usize, DMat4)>,
    moves: bool,
}

/// Blender's `get_valid_abc_name`.
fn valid(name: &str) -> String {
    name.replace([' ', '.', ':', '/'], "_")
}

fn matrix_world(engine: &NativeEngine, object: Handle) -> DomResult<DMat4> {
    let cols = match engine.standalone_world_matrix(object)? {
        Some(world) => world,
        None => engine.object_world_matrix(object)?,
    };
    Ok(Mat4::from_cols_array(&cols).as_dmat4())
}

/// Blender's `BKE_object_moves_in_time`.
fn moves(engine: &NativeEngine, object: Handle, parents: bool) -> DomResult<bool> {
    let value = engine.value(object)?;
    let animated = value.follow("adt").is_some_and(|adt| {
        adt.ptr("action") != 0
            || adt.list("nla_tracks").next().is_some()
            || adt.list("drivers").next().is_some()
    });
    if animated || value.list("constraints").next().is_some() || value.ptr("rigidbody_object") != 0 {
        return Ok(true);
    }
    match engine.ptr(object, "parent")? {
        Some(parent) if parents => moves(engine, parent, parents),
        _ => Ok(false),
    }
}

/// Members of a collection instance in Blender's dupli order, with each one's
/// offset into the instancer's space.
fn duplis(engine: &NativeEngine, instancer: Handle) -> DomResult<Vec<(Handle, DMat4)>> {
    let value = engine.value(instancer)?;
    if value.int("transflag") & (1 << 8) == 0 {
        return Ok(Vec::new());
    }
    let Some(collection) = value.follow("instance_collection") else {
        return Ok(Vec::new());
    };
    let offset = Vec3::from_array(collection.floats::<3>("instance_offset")).as_dvec3();
    let mut members = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = vec![collection];
    let mut visited = HashSet::new();
    while let Some(collection) = pending.pop() {
        if !visited.insert(collection.old()) {
            continue;
        }
        for entry in collection.list("gobject") {
            let old = entry.ptr("ob");
            if old != 0 && seen.insert(old) {
                members.push(old);
            }
        }
        let children: Vec<_> = collection
            .list("children")
            .filter_map(|child| child.follow("collection"))
            .collect();
        pending.extend(children.into_iter().rev());
    }
    let mut out = Vec::with_capacity(members.len());
    let by_address: HashMap<u64, Handle> = engine
        .items(Kind::Object)
        .into_iter()
        .map(|h| (h.old(), h))
        .collect();
    for old in members {
        if let Some(&member) = by_address.get(&old) {
            let world = matrix_world(engine, member)?;
            out.push((member, DMat4::from_translation(-offset) * world));
        }
    }
    Ok(out)
}

fn user_properties(engine: &NativeEngine, id: Handle) -> DomResult<Vec<UserProperty>> {
    let mut out = Vec::new();
    for key in engine.idprop_keys(id)? {
        if key == "alembic_subd_holes" || key == "cycles" {
            continue;
        }
        let value = engine.idprop_get(id, &key)?;
        let items = match &value {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        };
        let int = |v: &&Value| v.as_i64().and_then(|v| i32::try_from(v).ok());
        let value = if items.iter().all(|v| v.is_boolean()) {
            UserValue::Bools(items.iter().filter_map(|v| v.as_bool()).collect())
        } else if items.iter().all(|v| int(v).is_some()) {
            UserValue::Ints(items.iter().filter_map(int).collect())
        } else if items.iter().all(|v| v.is_number()) {
            UserValue::Doubles(items.iter().filter_map(|v| v.as_f64()).collect())
        } else if items.iter().all(|v| v.is_string()) {
            UserValue::Strings(items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        } else {
            continue;
        };
        if !items.is_empty() {
            out.push(UserProperty { name: key, value, scalar: false });
        }
    }
    Ok(out)
}

/// The tags Blender's reader uses to restore the active color layer.
fn color_tags(engine: &NativeEngine, data: Handle) -> DomResult<Vec<UserProperty>> {
    let value = engine.value(data)?;
    if value.ty() != "Mesh" {
        return Ok(Vec::new());
    }
    let active = value.string("active_color_attribute");
    let default = value.string("default_color_attribute");
    if active.is_empty() || default.is_empty() {
        return Ok(Vec::new());
    }
    Ok([("blender:active_color_attribute", active), ("blender:default_color_attribute", default)]
        .into_iter()
        .map(|(name, value)| UserProperty {
            name: name.into(),
            value: UserValue::Strings(vec![valid(value)]),
            scalar: true,
        })
        .collect())
}

fn collect<W: Write + Seek>(
    engine: &mut NativeEngine,
    opt: &Options,
    frames: &BTreeMap<Time, (bool, bool)>,
    wanted: Option<&HashSet<String>>,
    encoder: &mut Encoder<W>,
) -> DomResult<(Vec<ExportNode>, Vec<String>)> {
    let scene = engine.active_scene()?;
    let collection = match &opt.collection {
        Some(name) => engine.find(Kind::Collection, name).map_err(|_| {
            ShimError::invalid(format!("Alembic Export: Unable to find collection '{name}'"))
        })?,
        None => engine
            .ptr(scene, "collection")?
            .ok_or_else(|| ShimError::missing("scene collection"))?,
    };
    let members = ba_core::dom::deformable::collection_objects(engine.value(collection)?);
    let mut entries = Vec::<Entry>::new();
    let mut indices = HashMap::new();
    let mut warnings = Vec::new();
    for object in engine.items(Kind::Object) {
        let value = engine.value(object)?;
        if !members.contains(&object.old())
            || wanted.is_some_and(|s| !s.contains(value.id_name()))
            || hidden(engine, object, opt.render)
        {
            continue;
        }
        let mut chain = Vec::new();
        let mut next = Some(object);
        while let Some(h) = next {
            if indices.contains_key(&h) {
                break;
            }
            if chain.len() >= 128 {
                return Err(ShimError::invalid(
                    "Alembic export hierarchy is cyclic or too deep",
                ));
            }
            chain.push(h);
            next = if opt.flatten {
                None
            } else {
                engine.ptr(h, "parent")?
            };
        }
        while let Some(h) = chain.pop() {
            let parent = if opt.flatten {
                None
            } else {
                engine
                    .ptr(h, "parent")?
                    .and_then(|p| indices.get(&p).copied())
            };
            indices.insert(h, entries.len());
            entries.push(Entry {
                object: h,
                parent,
                dupli: None,
                moves: moves(engine, h, opt.flatten)?,
            });
        }
    }
    let mut suffixes = Vec::new();
    for index in 0..entries.len() {
        let instancer = entries[index].object;
        for (suffix, (member, local)) in duplis(engine, instancer)?.into_iter().enumerate() {
            suffixes.push((entries.len(), suffix));
            entries.push(Entry {
                object: member,
                parent: (!opt.flatten).then_some(index),
                dupli: Some((index, local)),
                moves: true,
            });
        }
    }
    let suffixes: HashMap<usize, usize> = suffixes.into_iter().collect();
    let mut subdivision = HashMap::new();
    for entry in &entries {
        let object = entry.object;
        if !opt.apply_subdiv {
            let flag = if opt.render {
                "show_render"
            } else {
                "show_viewport"
            };
            if let Some(last) = engine.modifiers(object)?.last().copied()
                && matches!(engine.modifier_kind(last)?, "SUBSURF" | "MULTIRES")
                && engine.get_json(last, flag)?.as_bool() == Some(true)
            {
                if opt.subdiv && engine.modifier_kind(last)? == "SUBSURF" {
                    subdivision.insert(object, last);
                }
                engine.set_json(last, flag, json!(false))?;
            }
        }
    }
    let mut nodes = Vec::<ExportNode>::with_capacity(entries.len());
    let mut shape_paths = Vec::<String>::with_capacity(entries.len());
    let mut originals = HashMap::<Handle, usize>::new();
    for (index, entry) in entries.iter().enumerate() {
        let value = engine.value(entry.object)?;
        let data = engine.ptr(entry.object, "data")?;
        let mut name = value.id_name().to_owned();
        if let Some(suffix) = suffixes.get(&index) {
            name = format!("{name}-{suffix}");
        }
        let name = valid(&name);
        let shape_name = value
            .follow("data")
            .map(|d| valid(d.id_name()))
            .unwrap_or_default();
        let parent_path = entry.parent.map_or("", |p| {
            shape_paths[p].rsplit_once('/').map_or("", |(path, _)| path)
        });
        shape_paths.push(format!("{parent_path}/{name}/{shape_name}"));
        let mut node = ExportNode {
            name,
            shape_name,
            parent: entry.parent,
            ..Default::default()
        };
        if opt.custom_properties {
            node.properties = user_properties(engine, entry.object)?;
            if let Some(data) = data {
                node.shape_properties = user_properties(engine, data)?;
            }
        }
        if let Some(data) = data {
            node.shape_properties.extend(color_tags(engine, data)?);
        }
        if opt.instancing {
            // A dupli of an object that is written anyway, or written before, is an instance.
            match originals.get(&entry.object) {
                Some(&original) if entry.dupli.is_some() => {
                    let ty = data.map(|d| engine.value(d).map(|v| v.ty())).transpose()?;
                    let schema = match ty {
                        Some("Mesh") => Some("AbcGeom_PolyMesh_v1"),
                        Some("Curve" | "Curves") => Some("AbcGeom_Curve_v2"),
                        Some("PointCloud") => Some("AbcGeom_Points_v1"),
                        _ => None,
                    };
                    node.instance = schema.map(|schema| (shape_paths[original].clone(), schema));
                }
                _ => {
                    originals.entry(entry.object).or_insert(index);
                }
            }
        }
        nodes.push(node);
    }
    let steady_meshes = entries.iter().map(|entry| engine.object_polygon_export_is_static(entry.object))
        .collect::<DomResult<Vec<_>>>()?;
    let mut worlds = Vec::<DMat4>::with_capacity(entries.len());
    // An unchanged frame needs a fresh graph only for evaluated inputs:
    // modifiers may read external caches even when the frame does not move.
    let refresh = entries.iter().try_fold(false, |refresh, entry| {
        DomResult::Ok(refresh || entry.moves || engine.value(entry.object)?.ptr("modifiers.first") != 0)
    })?;
    for (&Time(time), &(x, g)) in frames {
        let floor = time.floor();
        let subframe = (time - floor) as f32;
        let seek = engine.frame() != floor as i32 || engine.subframe() != subframe;
        if seek {
            engine.frame_set_subframe(floor as i32, subframe)?;
        }
        if seek || refresh {
            engine.prepare_polygon_export()?;
        }
        worlds.clear();
        for ((entry, node), &steady_mesh) in entries.iter().zip(&mut nodes).zip(&steady_meshes) {
            let object = entry.object;
            if x {
                let world = match entry.dupli {
                    Some((instancer, local)) => worlds[instancer] * local,
                    None => matrix_world(engine, object)?,
                };
                let local = if let Some(parent) = node.parent {
                    let parent = worlds[parent];
                    if parent.determinant().abs() < 1e-20 {
                        return Err(ShimError::invalid(format!(
                            "Object '{}': parent transform is singular",
                            node.name
                        )));
                    }
                    parent.inverse() * world
                } else {
                    DMat4::from_scale(DVec3::splat(opt.scale)) * world
                };
                worlds.push(world);
                node.transforms.push(local);
                node.hidden.push(hidden(engine, object, opt.render));
            }
            if g && node.instance.is_none() {
                let encode_failed = |e: ba_alembic::Error| ShimError::invalid(e.to_string());
                if steady_mesh && node.stream.repeat_last().map_err(encode_failed)? {
                    continue;
                }
                let mut extra = Vec::new();
                if let Some(geometry) = sample(
                    engine,
                    object,
                    opt,
                    subdivision.get(&object).copied(),
                    true,
                    &mut warnings,
                    &mut extra,
                )? {
                    let _encode = ba_core::dom::file_phase("alembic.encode_sample");
                    encoder.push(&mut node.stream, &geometry).map_err(encode_failed)?;
                }
                for (name, shapes) in extra {
                    let i = node.extra_streams.iter().position(|(n, _)| *n == name).unwrap_or_else(|| {
                        node.extra_streams.push((name, Default::default()));
                        node.extra_streams.len() - 1
                    });
                    for shape in &shapes {
                        let _encode = ba_core::dom::file_phase("alembic.encode_sample");
                        encoder.push(&mut node.extra_streams[i].1, shape).map_err(encode_failed)?;
                    }
                }
            }
        }
    }
    // Blender writes one transform sample for an object that does not move.
    for (entry, node) in entries.iter().zip(&mut nodes) {
        if !entry.moves {
            node.transforms.truncate(1);
            node.hidden.truncate(1);
        }
    }
    Ok((nodes, warnings))
}
fn hidden(engine: &NativeEngine, object: Handle, render: bool) -> bool {
    engine.evaluated_value(object).is_ok_and(|value| {
        let field = if value.field("visibility_flag").is_some() {
            "visibility_flag"
        } else {
            "restrictflag"
        };
        value.int(field) & if render { 4 } else { 1 } != 0
    })
}
fn sample(
    engine: &NativeEngine,
    object: Handle,
    opt: &Options,
    subd: Option<Handle>,
    visible: bool,
    warnings: &mut Vec<String>,
    extra_shapes: &mut Vec<(String, Vec<Geometry>)>,
) -> DomResult<Option<Geometry>> {
    let o = engine.value(object)?;
    let name = o.id_name();
    let Some(data) = engine.ptr(object, "data")? else {
        return Ok(None);
    };
    let v = engine.value(data)?;
    if matches!(v.ty(), "Curves" | "PointCloud")
        && !opt.curves_as_mesh
        && let Some(modifier) = o.list("modifiers").find(|m| {
            m.ty() == "MeshSeqCacheModifierData"
                && m.int("modifier.mode") & if opt.render { 2 } else { 1 } != 0
        })
    {
        let document = engine.file_path();
        let dir = std::path::Path::new(&document)
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        match ba_core::blend_bridge::alembic::cached_geometry(
            engine.document(),
            dir,
            modifier,
            f64::from(engine.frame()) + f64::from(engine.subframe()),
        ) {
            Ok(Some(sample)) => {
                for warning in sample.warnings {
                    warn(warnings, name, &warning);
                }
                return Ok(Some(sample.geometry));
            }
            Ok(None) => {}
            Err(error) => warn(
                warnings,
                name,
                &format!("Alembic geometry cache: {error:#}"),
            ),
        }
    }
    let value = match v.ty() {
        "Mesh" => {
            let mut local = Vec::new();
            let mesh = if opt.render {
                engine.object_render_polygon_mesh(object, &mut local, None)?
            } else {
                engine.object_polygon_mesh_in(object, true, &mut local, None)?
            };
            scene::append_warnings(warnings, local);
            let Some(mesh) = mesh else {
                return Err(ShimError::invalid(format!(
                    "Object '{name}': no evaluated mesh to export"
                )));
            };
            if opt.hair || opt.particles {
                sample_particle_shapes(engine, object, &mesh.mesh, opt, extra_shapes, warnings)?;
            }
            Geometry::Mesh(mesh_geometry(
                engine, object, mesh.mesh, mesh.authored, opt, subd, visible, warnings,
            )?)
        }
        "Curves" if !opt.curves_as_mesh => {
            if let Some(c) = super::curves::capture(engine, data) {
                Geometry::Curves(c)
            } else {
                warn(
                    warnings,
                    name,
                    "Alembic cannot represent Curves with mixed bases, mixed cyclicity, or invalid controls",
                );
                return Ok(None);
            }
        }
        "Curve" if !opt.curves_as_mesh => {
            if let Some(c) = legacy_curve(v) {
                Geometry::Curves(c)
            } else {
                warn(warnings, name, "legacy curve spline schema is not exported");
                Geometry::Curves(Curves::default())
            }
        }
        "Curve" | "Curves" => {
            let mesh = if v.ty() == "Curves" {
                ba_blend::strands::tessellate(engine.document(), data.old()).map(std::sync::Arc::new)
            } else if o.ptr("modifiers.first") == 0 {
                ba_blend::curves::legacy_display_mesh(engine.evaluated_value(data)?, opt.render)
                    .map(std::sync::Arc::new)
            } else if opt.render {
                engine.object_render_polygon_mesh(object, warnings, None)?.map(|read| read.mesh)
            } else {
                engine.object_polygon_mesh_in(object, true, warnings, None)?.map(|read| read.mesh)
            };
            let Some(mesh) = mesh else {
                warn(
                    warnings,
                    name,
                    "curve could not be converted to an evaluated mesh",
                );
                return Ok(None);
            };
            Geometry::Mesh(mesh_geometry(
                engine, object, mesh, false, opt, subd, visible, warnings,
            )?)
        }
        "PointCloud" => {
            let Some((positions, radius)) =
                ba_blend::strands::point_cloud_points(engine.document(), data.old())
            else {
                warn(warnings, name, "point cloud has unsupported data");
                return Ok(None);
            };
            let attributes = ba_blend::strands::point_cloud_velocity(engine.document(), data.old())
                .map(|v| velocity_attribute(v.into_flattened()))
                .into_iter()
                .collect();
            Geometry::Points(Points {
                ids: (0..positions.len() as u64).collect(),
                positions,
                widths: export_widths(radius),
                attributes,
            })
        }
        "Camera" => {
            let value = engine.evaluated_value(data)?;
            let number =
                |key, default| value.field(key).map_or(default, |v| f64::from(v.float("")));
            let x = number("sensor_x", 36.) / 10.;
            let y = number("sensor_y", 24.) / 10.;
            if engine.get_json(data, "type")?.as_str() != Some("PERSP") {
                warn(
                    warnings,
                    name,
                    "Alembic camera schema stores perspective optics only",
                );
            }
            Geometry::Camera([
                number("lens", 50.),
                x,
                x * number("shiftx", 0.),
                y,
                x * number("shifty", 0.),
                1.,
                0.,
                0.,
                0.,
                0.,
                number("dof.aperture_fstop", 2.8),
                number("dof.focus_distance", 10.),
                0.,
                1.,
                number("clipsta", 0.1),
                number("clipend", 1000.),
            ])
        }
        _ => {
            warn(
                warnings,
                name,
                &format!("Alembic does not export {} data", v.ty()),
            );
            return Ok(None);
        }
    };
    Ok(Some(value))
}
fn sample_particle_shapes(
    engine: &NativeEngine,
    object: Handle,
    evaluated: &mesh::Mesh,
    opt: &Options,
    shapes: &mut Vec<(String, Vec<Geometry>)>,
    warnings: &mut Vec<String>,
) -> DomResult<()> {
    let o = engine.value(object)?;
    let name = o.id_name();
    let mut rest = None;
    let mode = if opt.render { 2 } else { 1 };
    for m in o
        .list("modifiers")
        .filter(|m| m.ty() == "ParticleSystemModifierData" && m.int("modifier.mode") & mode != 0)
    {
        let Some(system) = m.follow("psys") else {
            continue;
        };
        let Some(settings) = system.follow("part") else {
            continue;
        };
        let label = system.string("name");
        if settings.int("type") != 2 {
            if opt.particles && settings.int("type") == 0 {
                let frame = engine.frame() as f32 + engine.subframe();
                let document = engine.file_path();
                let dir = std::path::Path::new(&document)
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."));
                match ba_core::blend_bridge::particle_export(
                    engine.document(),
                    dir,
                    object.old(),
                    system.old(),
                    frame,
                    opt.render,
                    warnings,
                ) {
                    Ok(rows) => {
                        let cols: [f32; 16] =
                            serde_json::from_value(engine.get_json(object, "matrix_world")?)
                                .map_err(|_| {
                                    ShimError::invalid("invalid particle emitter matrix_world")
                                })?;
                        let world = Mat4::from_cols_array(&cols);
                        if world.determinant().abs() < 1e-20 {
                            return Err(ShimError::invalid(format!(
                                "Object '{name}': particle emitter transform is singular"
                            )));
                        }
                        let inverse = world.inverse();
                        let mut positions = Vec::with_capacity(rows.len());
                        let mut velocity = Vec::with_capacity(rows.len() * 3);
                        let mut widths = Vec::with_capacity(rows.len());
                        for (_, pos, displacement, size) in rows {
                            positions
                                .push(inverse.transform_point3(Vec3::from_array(pos)).to_array());
                            velocity.extend(displacement);
                            widths.push(size);
                        }
                        push_particle_shape(
                            shapes,
                            label,
                            Geometry::Points(Points {
                                // Blender numbers the visible rows densely, even
                                // when some particle indices are missing.
                                ids: (0..positions.len() as u64).collect(),
                                positions,
                                widths: Some(Attribute {
                                    name: "width".into(),
                                    interpretation: String::new(),
                                    extent: 1,
                                    scope: Scope::Vertex,
                                    values: Values::Floats(widths),
                                }),
                                attributes: vec![Attribute {
                                    name: "velocity".into(),
                                    interpretation: "vector".into(),
                                    extent: 3,
                                    scope: Scope::Vertex,
                                    values: Values::Floats(velocity),
                                }],
                            }),
                        );
                    }
                    Err(e) => warn(
                        warnings,
                        name,
                        &format!("particle emitter '{label}': {e:#}"),
                    ),
                }
            }
            continue;
        }
        if !opt.hair {
            continue;
        }
        if rest.is_none() {
            rest = Some(engine.mesh_read(object)?);
        }
        let rest = rest.as_ref().unwrap();
        let use_stack = settings.int("use_modifier_stack") != 0;
        let emitter = if use_stack || evaluated.positions.len() == rest.positions.len() {
            evaluated
        } else {
            rest
        };
        let strands =
            ba_blend::hair::particle_strands_with_rest(m, emitter, rest, !use_stack, 1., false);
        let (positions, counts) = if let Some(strands) = strands {
            let counts = strands.offsets.windows(2).map(|w| w[1] - w[0]).collect();
            (strands.positions, counts)
        } else {
            warn(
                warnings,
                name,
                &format!("hair particle system '{label}' has no evaluated strands"),
            );
            (Vec::new(), Vec::new())
        };
        push_particle_shape(
            shapes,
            label,
            Geometry::Curves(Curves {
                positions,
                counts,
                basis: [1, 0, 0, 0],
                ..Default::default()
            }),
        );
    }
    Ok(())
}
fn push_particle_shape(shapes: &mut Vec<(String, Vec<Geometry>)>, label: &str, geometry: Geometry) {
    if let Some((_, samples)) = shapes.iter_mut().find(|(name, _)| name == label) {
        samples.push(geometry);
    } else {
        shapes.push((label.into(), vec![geometry]));
    }
}
fn warn(warnings: &mut Vec<String>, object: &str, warning: &str) {
    let warning = format!("Object '{object}': {warning}");
    if !warnings.contains(&warning) {
        warnings.push(warning);
    }
}
/// Z-up velocities, three floats per point; the writer converts the axes.
pub(super) fn velocity_attribute(values: Vec<f32>) -> Attribute {
    Attribute {
        name: "velocity".into(),
        interpretation: "vector".into(),
        extent: 3,
        scope: Scope::Vertex,
        values: Values::Floats(values),
    }
}
fn export_widths(radii: Vec<f32>) -> Option<Attribute> {
    (!radii.is_empty()).then(|| Attribute {
        name: "width".into(),
        scope: Scope::Vertex,
        interpretation: String::new(),
        extent: 1,
        values: Values::Floats(radii.into_iter().map(|r| r * 2.).collect()),
    })
}
fn legacy_curve(curve: ba_blend::Value<'_>) -> Option<Curves> {
    let mut result = Curves {
        basis: [1, 0, 0, 0],
        ..Default::default()
    };
    let mut radii = Vec::new();
    let mut cyclic = None;
    let mut spline_type = None;
    for nurb in curve.list("nurb") {
        let ty = nurb.int("type") & 7;
        if !matches!(ty, 0 | 4) || nurb.int("pntsv") != 1 || spline_type.is_some_and(|s| s != ty) {
            return None;
        }
        spline_type = Some(ty);
        let count = usize::try_from(nurb.int("pntsu")).ok()?;
        let looped = nurb.int("flagu") & 1 != 0;
        if cyclic.is_some_and(|v| v != looped) {
            return None;
        }
        cyclic = Some(looped);
        if ty == 4 {
            let order = usize::try_from(nurb.int("orderu")).ok()?;
            if order < 2 || order > count {
                return None;
            }
            let bytes = nurb
                .data("knotsu")?
                .get(..count.checked_add(order)?.checked_mul(4)?)?;
            let endian = nurb.header().endian;
            let values = bytes.as_chunks::<4>().0.iter().map(|&b| endian.f32(b));
            result.knots.extend(values);
            result.orders.push(u8::try_from(order).ok()?);
            result.basis = [2, 0, 2, 2];
        }
        let before = result.positions.len();
        for p in nurb.array("bp").take(count) {
            let [x, y, z, w] = p.floats::<4>("vec");
            result.positions.push([x, y, z]);
            if ty == 4 {
                result.weights.push(w);
            }
            radii.push(p.float("radius"));
        }
        if result.positions.len() - before != count {
            return None;
        }
        result.counts.push(u32::try_from(count).ok()?);
    }
    result.basis[1] = u8::from(cyclic?);
    result.widths = export_widths(radii);
    Some(result)
}
fn scope(domain: MeshDomain) -> Option<Scope> {
    match domain {
        MeshDomain::Point => Some(Scope::Vertex),
        MeshDomain::Face => Some(Scope::Uniform),
        MeshDomain::Corner => Some(Scope::FaceVarying),
        _ => None,
    }
}
/// Blender's `mesh.corner_normals()`, or `None` on the point domain, where
/// its Alembic writer stores no normals.
fn corner_normals(mesh: &mesh::Mesh) -> DomResult<Option<std::borrow::Cow<'_, [[f32; 3]]>>> {
    use std::borrow::Cow;
    let failed = |e: ba_blend::Error| ShimError::invalid(e.to_string());
    if mesh.custom_normals.is_none() && !mesh.sharp_face.contains(&true) && !mesh.sharp_edge.contains(&true) {
        return Ok(None);
    }
    if let Some(CustomNormals::Encoded(MeshDomain::Corner, pairs)) = &mesh.custom_normals
        && let Some(normals) = mesh.decode_corner_normal_pairs(pairs).map_err(failed)?
    {
        return Ok(Some(Cow::Owned(normals)));
    }
    let all_sharp = |flags: &[bool]| !flags.is_empty() && flags.iter().all(|&value| value);
    let normals = match &mesh.custom_normals {
        Some(CustomNormals::Float(MeshDomain::Corner, values)) => Some(Cow::Borrowed(values.as_slice())),
        Some(CustomNormals::Float(MeshDomain::Face, values)) => Some(Cow::Owned(
            mesh.face_offsets
                .windows(2)
                .zip(values)
                .flat_map(|(w, &n)| std::iter::repeat_n(n, (w[1] - w[0]) as usize))
                .collect(),
        )),
        Some(CustomNormals::Float(MeshDomain::Point, _)) => None,
        _ if all_sharp(&mesh.sharp_face) || all_sharp(&mesh.sharp_edge) => {
            let mut normals = Vec::with_capacity(mesh.corner_verts.len());
            for face in mesh.face_offsets.windows(2) {
                let corners = &mesh.corner_verts[face[0] as usize..face[1] as usize];
                let normal = mesh::face_normal(&mesh.positions, corners).map_err(failed)?;
                normals.extend(std::iter::repeat_n(normal, corners.len()));
            }
            Some(Cow::Owned(normals))
        }
        _ => Some(Cow::Owned(mesh.auto_corner_normals().map_err(failed)?)),
    };
    Ok(normals.filter(|n| n.len() == mesh.corner_verts.len()))
}
fn triangulated_corner_normals(
    file: &ba_blend::Blend<'_>, mesh: &mesh::Mesh, counts: &[u32], corners: &[usize], faces: &[usize],
) -> DomResult<Option<Vec<[f32; 3]>>> {
    let packed = super::super::mesh_export::source_corner_normal_pairs(file, mesh)?;
    let Some(pairs) = super::super::mesh_export::raw_corner_normal_pairs(mesh, packed.as_deref()) else {
        return Ok(corner_normals(mesh)?.map(|normals| rows(&normals, Some(corners)).collect()));
    };
    let mut out = mesh::Mesh {
        positions: mesh.positions.clone(),
        edges: mesh.edges.clone(),
        corner_verts: rows(&mesh.corner_verts, Some(corners)).collect(),
        corner_edges: Vec::with_capacity(corners.len()).into(),
        face_offsets: Vec::with_capacity(counts.len() + 1).into(),
        sharp_face: rows(&mesh.sharp_face, Some(faces)).collect(),
        sharp_edge: mesh.sharp_edge.clone(),
        ..mesh::Mesh::default()
    };
    let key = |a: i32, b: i32| (a.min(b), a.max(b));
    let mut ids: rustc_hash::FxHashMap<_, _> = out.edges.iter()
        .enumerate().map(|(i, &[a, b])| (key(a, b), i as i32)).collect();
    out.face_offsets.push(0);
    let mut start = 0;
    for &count in counts {
        let end = start + count as usize;
        let ring = &out.corner_verts[start..end];
        for (&a, &b) in ring.iter().zip(ring[1..].iter().chain(&ring[..1])) {
            let index = *ids.entry(key(a, b)).or_insert_with(|| {
                let index = out.edges.len() as i32;
                out.edges.push([a, b]);
                index
            });
            out.corner_edges.push(index);
        }
        out.face_offsets.push(end as i32);
        start = end;
    }
    if !out.sharp_edge.is_empty() {
        out.sharp_edge.resize(out.edges.len(), false);
    }
    out.custom_normals = Some(CustomNormals::Encoded(MeshDomain::Corner, corners.iter().map(|&c| pairs(c)).collect()));
    Ok(corner_normals(&out)?.map(std::borrow::Cow::into_owned))
}

/// Blender's triangle order: the last triangle of a face keeps the face's
/// place and the others follow the last polygon.
fn triangulated(mesh: &mesh::Mesh, opt: &Options) -> DomResult<(Vec<u32>, Vec<usize>, Vec<usize>)> {
    if !opt.triangulate {
        let counts = mesh.face_offsets.windows(2).map(|w| (w[1] - w[0]) as u32).collect();
        return Ok((counts, Vec::new(), Vec::new()));
    }
    let faces = mesh.face_offsets.windows(2).map(|w| (w[0] as usize, w[1] as usize));
    let mut head = Vec::with_capacity(mesh.face_count());
    let mut tail = Vec::new();
    let mut tris = Vec::new();
    for (face, (a, b)) in faces.enumerate() {
        let n = b - a;
        if n <= 3 {
            head.push((face, (a..b).collect::<Vec<_>>()));
            continue;
        }
        let p = |i: usize| Vec3::from_array(mesh.positions[mesh.corner_verts[a + i] as usize]);
        tris.clear();
        if n == 4 {
            let first = quad_split([p(0), p(1), p(2), p(3)], opt.quad_method);
            let s = usize::from(!first);
            tris.extend([[s, s + 1, s + 2], [s, s + 2, (s + 3) % 4]]);
        } else {
            ba_blend::triangulate::triangles(n, |i| p(i).to_array(), &mut tris).map_err(|_| {
                ShimError::invalid(format!("cannot triangulate polygon {face}"))
            })?;
            if opt.ngon_method == "BEAUTY" {
                let normal = (0..n).map(|i| p(i).cross(p((i + 1) % n))).sum::<Vec3>().normalize_or_zero();
                ba_core::bmesh::beautify_triangles(&mut tris, p, normal);
            }
        }
        let last = tris.pop().ok_or_else(|| ShimError::invalid("empty triangulation"))?;
        head.push((face, last.map(|i| a + i).to_vec()));
        tail.extend(tris.iter().map(|t| (face, t.map(|i| a + i).to_vec())));
    }
    head.append(&mut tail);
    let mut counts = Vec::with_capacity(head.len());
    let mut corners = Vec::new();
    let mut source = Vec::with_capacity(head.len());
    for (face, ring) in head {
        counts.push(ring.len() as u32);
        corners.extend(ring);
        source.push(face);
    }
    Ok((counts, corners, source))
}
/// Whether a quad is split along its first diagonal, as Blender's
/// `BM_mesh_triangulate` chooses.
fn quad_split([a, b, c, d]: [Vec3; 4], method: &str) -> bool {
    let primary = a.distance_squared(c);
    let alternate = b.distance_squared(d);
    match method {
        "FIXED" => true,
        "FIXED_ALTERNATE" => false,
        "LONGEST_DIAGONAL" => primary > alternate,
        "SHORTEST_DIAGONAL" => primary < alternate,
        _ => {
            let on_primary = (b - a).cross(c - a).dot((c - a).cross(d - a));
            let on_alternate = (c - b).cross(d - b).dot((d - b).cross(a - b));
            if on_alternate < 0. {
                return true;
            }
            if on_primary < 0. {
                return false;
            }
            let n = ((b - a).cross(c - a) + (c - a).cross(d - a)).normalize_or_zero();
            let project = |v: Vec3| v - n * v.dot(n);
            let [b, c, d] = [project(b - a), project(c - a), project(d - a)];
            let [ab, bc, cd, da] = [b.length(), c.distance(b), d.distance(c), d.length()];
            let ac = c.length();
            let bd = b.distance(d);
            let score = |x: Vec3, y: Vec3, perimeter: f32| x.cross(y).length() / perimeter;
            score(b, c, ab + bc + ac) + score(c, d, ac + cd + da)
                > score(c - b, d - b, bc + cd + bd) + score(d - b, -b, bd + da + ab)
        }
    }
}
/// Blender's `Pref`: the rest positions, carried through its texture space the
/// way its Alembic writer does it.
fn original_coordinates(positions: &[[f32; 3]]) -> Vec<f32> {
    let mut low = Vec3::INFINITY;
    let mut high = Vec3::NEG_INFINITY;
    for &p in positions {
        low = low.min(Vec3::from_array(p));
        high = high.max(Vec3::from_array(p));
    }
    let centre = (low + high) * 0.5;
    let size = Vec3::from_array(((high - low) * 0.5).to_array().map(|s| {
        if s == 0. {
            1.
        } else if s.abs() < 0.00001 {
            0.00001_f32.copysign(s)
        } else {
            s
        }
    }));
    positions
        .iter()
        .flat_map(|&p| {
            let n = (Vec3::from_array(p) - centre) / size;
            (Vec3::new(n.x, n.z, -n.y) * size + centre).to_array()
        })
        .collect()
}
fn mesh_geometry(
    engine: &NativeEngine,
    object: Handle,
    mesh: std::sync::Arc<mesh::Mesh>,
    authored_unchanged: bool,
    opt: &Options,
    subd: Option<Handle>,
    visible: bool,
    warnings: &mut Vec<String>,
) -> DomResult<Mesh> {
    let mut subdivision = if let Some(modifier) = subd {
        let value = engine.evaluated_value(modifier)?;
        let uv = value.int("uv_smooth");
        Some(ba_alembic::Subdivision {
            boundary: Some(if value.int("boundary_smooth") == 1 {
                1
            } else {
                2
            }),
            face_varying_boundary: Some(match uv {
                0 => 0,
                1..=3 => 1,
                5 => 2,
                _ => 3,
            }),
            propagate_corners: (1..=3).contains(&uv).then_some(i32::from(uv >= 2)),
            levels: Some([value.int("levels") as i32, value.int("renderLevels") as i32]),
            ..Default::default()
        })
    } else {
        None
    };
    if visible
        && let Some(s) = subdivision.as_mut()
        && let Ok(value) = engine.idprop_get(object, "alembic_subd_holes")
        && let Ok(holes) = serde_json::from_value::<Vec<u32>>(value)
    {
        if holes.iter().all(|&f| (f as usize) < mesh.face_count()) {
            s.holes = holes;
        } else {
            warn(
                warnings,
                engine.value(object)?.id_name(),
                "SubD hole tags do not match the exported face topology",
            );
        }
    }
    let mut out = Mesh {
        subd: subdivision.is_some(),
        subdivision,
        ..Default::default()
    };
    if !visible {
        return Ok(out);
    }
    let name = engine.value(object)?.id_name();
    let (counts, corners, faces) = triangulated(&mesh, opt)?;
    out.counts = counts;
    let corner_map = opt.triangulate.then_some(corners.as_slice());
    let face_map = opt.triangulate.then_some(faces.as_slice());
    out.indices = rows(&mesh.corner_verts, corner_map).map(|v| v as u32).collect();
    let map = |s: Scope| match s {
        Scope::FaceVarying => corner_map,
        Scope::Uniform => face_map,
        _ => None,
    };
    if opt.uv {
        for (i, uv) in mesh.uv_maps.iter().enumerate() {
            let attribute = Attribute {
                name: if i == 0 { uv.name.clone() } else { valid(&uv.name) },
                scope: Scope::FaceVarying,
                interpretation: "vector".into(),
                extent: 2,
                values: Values::Floats(rows(&uv.values, corner_map).flatten().collect()),
            };
            if i == 0 {
                out.uv = Some(attribute);
            } else {
                out.attributes.push(attribute);
            }
        }
    }
    let normals = if !opt.normals || out.subd {
        None
    } else if opt.triangulate && faces.len() != mesh.face_count() {
        triangulated_corner_normals(engine.document(), &mesh, &out.counts, &corners, &faces)?
            .map(|values| values.into_flattened())
    } else {
        corner_normals(&mesh)?.map(|values| values.into_owned().into_flattened())
    };
    if let Some(normals) = normals {
        out.normals = Some(Attribute {
            name: "N".into(),
            scope: Scope::FaceVarying,
            interpretation: "normal".into(),
            extent: 3,
            values: Values::Floats(normals),
        });
    }
    let data = engine.ptr(object, "data")?;
    if opt.orcos
        && let Some(data) = data
        && engine.value(data)?.ptr("key") != 0
    {
        let rest = engine.mesh_read(object)?;
        if rest.positions.len() == mesh.positions.len() {
            out.attributes.push(Attribute {
                name: "Pref".into(),
                scope: Scope::Vertex,
                interpretation: "vector".into(),
                extent: 3,
                values: Values::Floats(original_coordinates(&rest.positions)),
            });
        }
    }
    // The evaluated mesh carries its point velocity as a `.ba_pv.` column.
    if let Some(velocity) = mesh
        .colors
        .iter()
        .find(|a| a.name == ".ba_pv.velocity" && a.domain == MeshDomain::Point)
    {
        out.attributes.push(velocity_attribute(
            velocity.values.iter().flat_map(|&[x, y, z, _]| [x, y, z]).collect(),
        ));
    }
    let authored = engine.value(object)?.follow("data");
    for color in &mesh.colors {
        if color.name.starts_with('.') || color.domain == MeshDomain::Corner && !opt.colors {
            continue;
        }
        let Some(s) = scope(color.domain) else {
            warn(
                warnings,
                name,
                &format!("color attribute '{}' has an unsupported domain", color.name),
            );
            continue;
        };
        let byte = authored.is_some_and(|m| {
            m.array("attribute_storage.dna_attributes")
                .take(m.int("attribute_storage.dna_attributes_num").max(0) as usize)
                .any(|a| a.string("name") == color.name && a.int("data_type") == 9)
        });
        let colors = rows(&color.values, map(s))
            .flat_map(|rgba| {
                if byte {
                    ba_core::blend_bridge::alembic::mesh_color_bytes(rgba)
                        .map(|x| f32::from(x) / 255.)
                } else {
                    rgba
                }
            })
            .collect();
        out.attributes.push(Attribute {
            name: valid(&color.name),
            scope: s,
            interpretation: "rgba".into(),
            extent: 4,
            values: Values::Floats(colors),
        });
    }
    if opt.face_sets {
        let slots = engine.material_slots(object)?;
        let mut sets = BTreeMap::<String, Vec<u32>>::new();
        for i in 0..out.counts.len() {
            let face = face_map.map_or(i, |faces| faces[i]);
            let slot = mesh.material_indices.get(face).copied().unwrap_or(0).max(0) as usize;
            let slot = slot.min(slots.len().saturating_sub(1));
            if let Some(Some(material)) = slots.get(slot) {
                sets.entry(valid(engine.value(*material)?.id_name()))
                    .or_default()
                    .push(i as u32);
            }
        }
        if sets.is_empty() {
            let label = match slots.first() {
                Some(Some(material)) => valid(engine.value(*material)?.id_name()),
                _ => "default".into(),
            };
            sets.insert(label, (0..out.counts.len() as u32).collect());
        }
        out.face_sets.extend(sets);
    }
    let authored = (!authored_unchanged).then(|| engine.mesh_read(object).ok()).flatten();
    let authored = if authored_unchanged { Some(mesh.as_ref()) } else { authored.as_ref() };
    if let Some(authored) = authored
        && (authored_unchanged || (authored.positions.len() == mesh.positions.len()
            && authored.corner_verts == mesh.corner_verts
            && authored.face_offsets == mesh.face_offsets))
    {
        let (attrs, _) = engine
            .document()
            .generic_attributes(authored)
            .map_err(|e| ShimError::invalid(e.to_string()))?;
        for a in attrs {
            if let Some(subd) = out.subdivision.as_mut()
                && let AttributeValues::Float(values) = &a.values
            {
                let crease = |i: usize| {
                    values
                        .get(if a.single { 0 } else { i })
                        .copied()
                        .unwrap_or(0.)
                        .clamp(0., 1.)
                        .powi(2)
                        * 10.
                };
                match (a.name.as_str(), a.domain) {
                    ("crease_edge", MeshDomain::Edge) => {
                        subd.edges
                            .extend(authored.edges.iter().enumerate().filter_map(|(i, &pair)| {
                                let w = crease(i);
                                (w > 0.).then_some((pair.map(|v| v as u32), w))
                            }));
                        continue;
                    }
                    ("crease_vert", MeshDomain::Point) => {
                        subd.corners
                            .extend((0..mesh.positions.len()).filter_map(|i| {
                                let w = crease(i);
                                (w > 0.).then_some((i as u32, w))
                            }));
                        continue;
                    }
                    _ => {}
                }
            }
            if a.name.starts_with('.')
                || matches!(
                    a.name.as_str(),
                    "position" | "material_index" | "velocity" | "crease_vert" | "sharp_face" | "sharp_edge" | "custom_normal"
                )
            {
                continue;
            }
            let Some(s) = scope(a.domain) else {
                warn(
                    warnings,
                    name,
                    &format!("attribute '{}' has no Alembic edge scope", a.name),
                );
                continue;
            };
            let domain = if a.single { Scope::Constant } else { s };
            let (extent, interpretation, values) = match a.values {
                AttributeValues::Bool(v) => (1, "", Values::Booleans(remap(&v, map(domain)))),
                AttributeValues::Int(v) => (1, "", Values::Integers(remap(&v, map(domain)))),
                AttributeValues::Float(v) => (1, "", Values::Floats(remap(&v, map(domain)))),
                AttributeValues::Vector(v) => (
                    3,
                    "vector",
                    // Blender converts vector attributes to Y up.
                    Values::Floats(remap(&v, map(domain)).into_iter().flat_map(|[x, y, z]| [x, z, -y]).collect()),
                ),
            };
            out.attributes.push(Attribute {
                name: valid(&a.name),
                scope: domain,
                interpretation: interpretation.into(),
                extent,
                values,
            });
        }
    }
    out.positions = std::sync::Arc::try_unwrap(mesh)
        .map_or_else(|mesh| mesh.positions.to_vec(), |mesh| mesh.positions.into_vec());
    Ok(out)
}
fn rows<'a, T: Copy>(v: &'a [T], map: Option<&'a [usize]>) -> impl Iterator<Item = T> + 'a {
    (0..map.map_or(v.len(), <[usize]>::len))
        .filter_map(move |i| v.get(map.map_or(i, |indices| indices[i])).copied())
}
fn remap<T: Copy>(v: &[T], map: Option<&[usize]>) -> Vec<T> {
    map.map_or_else(|| v.to_vec(), |map| rows(v, Some(map)).collect())
}
