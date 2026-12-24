use super::{Attribute, Geometry, Scope, Values, number};
use crate::native_assets_ops::{
    NativeContext, elapsed_ms, failed,
    files::Output,
    flag, invalid,
    scene::{self, Selection},
};
use ba_alembic::{Curves, ExportNode, Mesh, Points, Sampling};
use ba_blend::mesh::{self, AttributeValues, CustomNormals, MeshDomain};
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use ba_protocol::CommandError;
use glam::{DMat4, DVec3, Mat4, Vec3};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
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
    let checkpoint = ctx.engine.checkpoint();
    let staged = collect(ctx.engine, &options, &frames, wanted.as_ref());
    let restored = ctx.engine.restore(&checkpoint);
    let (nodes, warnings) = staged?;
    restored?;
    let objects: Vec<_> = nodes.iter().map(|n| n.name.clone()).collect();
    let sampling = |offsets: Vec<f64>| Sampling {
        cycle: 1. / fps,
        times: offsets
            .into_iter()
            .map(|o| (f64::from(options.span.0) + o) / fps)
            .collect(),
    };
    let bytes = ba_alembic::encode(nodes, sampling(x_times), sampling(g_times), options.pack)
        .map_err(|e| failed(format!("Could not write Alembic '{}': {e}", path.display())))?;
    let len = bytes.len();
    ctx.files
        .publish(vec![Output::bytes(path.clone(), bytes)])?;
    Ok(
        json!({"path":path,"format":"ALEMBIC","bytes":len,"objects":objects,"warnings":warnings,"apply_modifiers":true,"elapsed_ms":elapsed_ms(started)}),
    )
}
fn collect(
    engine: &mut NativeEngine,
    opt: &Options,
    frames: &BTreeMap<Time, (bool, bool)>,
    wanted: Option<&HashSet<String>>,
) -> DomResult<(Vec<ExportNode>, Vec<String>)> {
    let available: HashSet<_> = scene::object_names(engine).into_iter().collect();
    let mut order = Vec::new();
    let mut indices = HashMap::new();
    let mut nodes = Vec::new();
    let mut warnings = Vec::new();
    for object in engine.items(Kind::Object) {
        let value = engine.value(object)?;
        let name = value.id_name();
        if !available.contains(name)
            || wanted.is_some_and(|s| !s.contains(name))
            || opt.visible && hidden(engine, object, opt.render)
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
            let value = engine.value(h)?;
            let parent = if opt.flatten {
                None
            } else {
                engine
                    .ptr(h, "parent")?
                    .and_then(|p| indices.get(&p).copied())
            };
            let name = value.id_name().to_owned();
            let shape_name = value
                .follow("data")
                .map(|d| d.id_name().to_owned())
                .unwrap_or_default();
            indices.insert(h, nodes.len());
            order.push(h);
            nodes.push(ExportNode {
                name,
                shape_name,
                parent,
                transforms: Vec::new(),
                hidden: Vec::new(),
                shapes: Vec::new(),
                extra_shapes: Vec::new(),
            });
        }
    }
    let mut subdivision = HashMap::new();
    if !opt.apply_subdiv {
        let flag = if opt.render {
            "show_render"
        } else {
            "show_viewport"
        };
        for &object in &order {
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
    let mut worlds = Vec::<DMat4>::with_capacity(order.len());
    for (&Time(time), &(x, g)) in frames {
        let floor = time.floor();
        engine.frame_set_subframe(floor as i32, (time - floor) as f32)?;
        engine.depsgraph_update()?;
        worlds.clear();
        for (&object, node) in order.iter().zip(nodes.iter_mut()) {
            if x {
                let cols: [f32; 16] =
                    serde_json::from_value(engine.get_json(object, "matrix_world")?)
                        .map_err(|_| ShimError::invalid("invalid object matrix_world"))?;
                let world = Mat4::from_cols_array(&cols).as_dmat4();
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
            if g {
                let visible = !opt.visible || !hidden(engine, object, opt.render);
                let selected = wanted.is_none_or(|s| s.contains(&node.name));
                if selected {
                    if let Some(geometry) = sample(
                        engine,
                        object,
                        opt,
                        subdivision.get(&object).copied(),
                        visible,
                        &mut warnings,
                        &mut node.extra_shapes,
                    )? {
                        node.shapes.push(geometry);
                    }
                }
            }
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
                engine.evaluated_polygon_mesh(object, &mut local)?
            } else {
                engine.object_polygon_mesh(object, true, &mut local)?
            };
            scene::append_warnings(warnings, local);
            let Some(mesh) = mesh else {
                return Err(ShimError::invalid(format!(
                    "Object '{name}': no evaluated mesh to export"
                )));
            };
            if opt.hair || opt.particles {
                sample_particle_shapes(engine, object, &mesh, opt, extra_shapes, warnings)?;
            }
            Geometry::Mesh(mesh_geometry(
                engine, object, mesh, opt, subd, visible, warnings,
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
                return Ok(None);
            }
        }
        "Curve" | "Curves" => {
            let mesh = if v.ty() == "Curves" {
                ba_blend::strands::tessellate(engine.document(), data.old())
            } else {
                engine.object_polygon_mesh(object, true, warnings)?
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
                engine, object, mesh, opt, subd, visible, warnings,
            )?)
        }
        "PointCloud" => {
            let Some((positions, radius)) =
                ba_blend::strands::point_cloud_points(engine.document(), data.old())
            else {
                warn(warnings, name, "point cloud has unsupported data");
                return Ok(None);
            };
            Geometry::Points(Points {
                ids: (0..positions.len() as u64).collect(),
                positions,
                widths: export_widths(radius),
                attributes: Vec::new(),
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
fn mesh_geometry(
    engine: &NativeEngine,
    object: Handle,
    mesh: mesh::Mesh,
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
    let walls = mesh
        .face_offsets
        .windows(2)
        .map(|w| (w[0] as usize, w[1] as usize));
    let mut corners = Vec::new();
    let mut faces = Vec::new();
    for (i, (a, b)) in walls.enumerate() {
        let n = b - a;
        if opt.triangulate && n > 3 {
            let pts: Vec<_> = mesh.corner_verts[a..b]
                .iter()
                .map(|&v| Vec3::from_array(mesh.positions[v as usize]))
                .collect();
            let tris = triangles(&pts).ok_or_else(|| {
                ShimError::invalid(format!("Object '{name}': cannot triangulate polygon {i}"))
            })?;
            for tri in tris {
                out.counts.push(3);
                corners.extend(tri.map(|c| a + c));
                faces.push(i);
            }
        } else {
            out.counts.push(n as u32);
            corners.extend(a..b);
            faces.push(i);
        }
    }
    out.indices = corners
        .iter()
        .map(|&i| mesh.corner_verts[i] as u32)
        .collect();
    let map = |s: Scope| match s {
        Scope::FaceVarying => Some(corners.as_slice()),
        Scope::Uniform => Some(faces.as_slice()),
        _ => None,
    };
    if opt.uv {
        for (i, uv) in mesh.uv_maps.iter().enumerate() {
            let data = remap(&uv.values, Some(&corners));
            let attribute = Attribute {
                name: uv.name.clone(),
                scope: Scope::FaceVarying,
                interpretation: "vector".into(),
                extent: 2,
                values: Values::Floats(data.into_iter().flatten().collect()),
            };
            if i == 0 {
                out.uv = Some(attribute);
            } else {
                out.attributes.push(attribute);
            }
        }
    }
    if opt.normals && !out.subd {
        let (scope, normals) = match &mesh.custom_normals {
            Some(CustomNormals::Float(d, values)) if scope(*d).is_some() => {
                let s = scope(*d).unwrap();
                (s, remap(values, map(s)))
            }
            _ => {
                let normals = faces
                    .iter()
                    .zip(out.counts.iter())
                    .flat_map(|(&f, &n)| {
                        let verts = mesh.face_verts(f).unwrap_or(&[]);
                        let normal = polygon_normal(
                            verts
                                .iter()
                                .map(|&i| Vec3::from(mesh.positions[i as usize])),
                        );
                        std::iter::repeat_n(normal.to_array(), n as usize)
                    })
                    .collect::<Vec<_>>();
                (Scope::FaceVarying, normals)
            }
        };
        if !normals.is_empty() {
            out.normals = Some(Attribute {
                name: "N".into(),
                scope,
                interpretation: "normal".into(),
                extent: 3,
                values: Values::Floats(normals.into_iter().flatten().collect()),
            });
        }
    }
    if opt.colors {
        let authored = engine.value(object)?.follow("data");
        for color in &mesh.colors {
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
            let colors = remap(&color.values, map(s))
                .into_iter()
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
                name: color.name.clone(),
                scope: s,
                interpretation: "rgba".into(),
                extent: 4,
                values: Values::Floats(colors),
            });
        }
    }
    if opt.face_sets {
        let mats = engine.material_slots(object)?;
        for (i, mat) in mats.into_iter().enumerate() {
            if let Some(m) = mat {
                let set = faces
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| {
                        mesh.material_indices.get(**f).copied().unwrap_or(0) == i as i32
                    })
                    .map(|(i, _)| i as u32)
                    .collect();
                out.face_sets
                    .push((engine.value(m)?.id_name().to_owned(), set));
            }
        }
    }
    let authored = engine.mesh_read(object).ok();
    if let Some(authored) = authored
        && authored.positions.len() == mesh.positions.len()
        && authored.corner_verts == mesh.corner_verts
        && authored.face_offsets == mesh.face_offsets
    {
        let (attrs, _) = engine
            .document()
            .generic_attributes(&authored)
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
                    "position" | "material_index" | "sharp_face" | "sharp_edge" | "custom_normal"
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
                    Values::Floats(remap(&v, map(domain)).into_iter().flatten().collect()),
                ),
            };
            out.attributes.push(Attribute {
                name: a.name,
                scope: domain,
                interpretation: interpretation.into(),
                extent,
                values,
            });
        }
    }
    out.positions = mesh.positions;
    Ok(out)
}
fn remap<T: Copy>(v: &[T], map: Option<&[usize]>) -> Vec<T> {
    map.map_or_else(
        || v.to_vec(),
        |map| map.iter().filter_map(|&i| v.get(i).copied()).collect(),
    )
}
fn polygon_normal(mut v: impl Iterator<Item = Vec3>) -> Vec3 {
    let Some(first) = v.next() else {
        return Vec3::Z;
    };
    let mut prev = first;
    let mut norm = Vec3::ZERO;
    for vertex in v {
        norm += prev.cross(vertex);
        prev = vertex;
    }
    (norm + prev.cross(first))
        .try_normalize()
        .unwrap_or(Vec3::Z)
}
fn triangles(p: &[Vec3]) -> Option<Vec<[usize; 3]>> {
    if p.len() == 4 {
        let convex = (0..4)
            .map(|i| (p[(i + 1) % 4] - p[i]).cross(p[(i + 2) % 4] - p[(i + 1) % 4]))
            .collect::<Vec<_>>();
        if convex.iter().all(|n| n.dot(convex[0]) > 0.) {
            return Some(
                if p[0].distance_squared(p[2]) <= p[1].distance_squared(p[3]) {
                    vec![[0, 1, 2], [0, 2, 3]]
                } else {
                    vec![[0, 1, 3], [1, 2, 3]]
                },
            );
        }
    }
    let normal = polygon_normal(p.iter().copied());
    let axis = normal.abs().max_element();
    let projection = |v: Vec3| {
        if normal.x.abs() == axis {
            (v.y, v.z)
        } else if normal.y.abs() == axis {
            (v.z, v.x)
        } else {
            (v.x, v.y)
        }
    };
    let p: Vec<_> = p.iter().copied().map(projection).collect();
    let orientation = if normal.x.abs() == axis {
        normal.x.signum()
    } else if normal.y.abs() == axis {
        normal.y.signum()
    } else {
        normal.z.signum()
    };
    let orient = |a: usize, b: usize, c: usize| {
        ((p[b].0 - p[a].0) * (p[c].1 - p[a].1) - (p[b].1 - p[a].1) * (p[c].0 - p[a].0))
            * orientation
    };
    let mut ids: Vec<_> = (0..p.len()).collect();
    let mut tris = Vec::with_capacity(p.len() - 2);
    while ids.len() > 3 {
        let len = ids.len();
        let (i, tri) = (0..len).find_map(|i| {
            let [a, b, c] = [ids[(i + len - 1) % len], ids[i], ids[(i + 1) % len]];
            if orient(a, b, c) <= 0.
                || ids.iter().copied().any(|j| {
                    j != a
                        && j != b
                        && j != c
                        && orient(a, b, j) >= 0.
                        && orient(b, c, j) >= 0.
                        && orient(c, a, j) >= 0.
                })
            {
                None
            } else {
                Some((i, [a, b, c]))
            }
        })?;
        ids.remove(i);
        tris.push(tri);
    }
    tris.push(ids.try_into().ok()?);
    Some(tris)
}
