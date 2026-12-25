use super::{NativeContext, elapsed_ms, failed, flag, invalid, scene};
use ba_alembic::{Archive, Attribute, Geometry, Object, Schema, Scope, Transform, Values};
use ba_core::dom::{
    Handle, Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, NativeEngine,
    Result as DomResult, ShimError,
};
use ba_protocol::CommandError;
use glam::Mat4;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Instant,
};

#[path = "alembic/curves.rs"]
mod curves;
#[path = "alembic/export.rs"]
mod export;
#[cfg(test)]
#[path = "alembic/tests.rs"]
mod tests;
pub(super) use export::export;

struct Item {
    name: String,
    shape_name: String,
    path: String,
    archive_parent: Option<usize>,
    xform: Option<Transform>,
    geometry: Option<ba_alembic::GeometrySample>,
    camera_samples: Vec<(f64, [f64; 16])>,
    visibility: Vec<(f64, Vec<f32>)>,
    hidden: bool,
}
struct Plan {
    items: Vec<Item>,
    warnings: Vec<String>,
    time_range: Option<(f64, f64)>,
    visits: usize,
}
impl Plan {
    fn read(archive: &Archive<'_>, scale: f64, fps: f64) -> ba_alembic::Result<Self> {
        let mut plan = Self {
            items: Vec::new(),
            warnings: Vec::new(),
            time_range: archive.time_range(),
            visits: 0,
        };
        plan.visit(archive, archive.top(), "", None, false, scale, fps, 0)?;
        Ok(plan)
    }
    fn visit(
        &mut self,
        archive: &Archive<'_>,
        object: Object<'_>,
        path: &str,
        parent: Option<usize>,
        hidden: bool,
        scale: f64,
        fps: f64,
        depth: usize,
    ) -> ba_alembic::Result<()> {
        self.visits += 1;
        if depth > 128 || self.visits >= 1 << 20 || path.len() >= 4096 {
            return Err(ba_alembic::Error::Invalid(
                "archive hierarchy exceeds the import limit",
            ));
        }
        let children = archive.children(object)?;
        let schema = archive.schema(object)?;
        let hidden = archive.hidden(object, 0.)?.unwrap_or(hidden);
        let mut folded = None;
        let next_parent = match schema {
            Some(Schema::Xform) => {
                let mut shape = None;
                for child in &children {
                    if geometry_schema(archive.schema(*child)?) {
                        if shape.is_some() {
                            shape = None;
                            break;
                        }
                        shape = Some(*child);
                    }
                }
                let shape_path = shape.map(|s| format!("{path}/{}", s.name));
                let visibility =
                    visibility_keys(archive, shape_path.as_deref().unwrap_or(path), fps)?;
                let geometry = shape
                    .map(|s| archive.geometry(s, 0., false, None))
                    .transpose()?;
                let camera = geometry
                    .as_ref()
                    .is_some_and(|g| matches!(g.geometry, Geometry::Camera(_)));
                let x = archive.transform(path, 0., camera, parent.is_none(), scale)?;
                let i = self.items.len();
                folded = shape.map(|s| s.name);
                self.items.push(Item {
                    name: object.name.into(),
                    shape_name: shape.map_or(object.name, |s| s.name).into(),
                    path: shape_path.unwrap_or_else(|| path.into()),
                    archive_parent: parent,
                    xform: Some(x),
                    geometry,
                    visibility,
                    camera_samples: if camera {
                        camera_samples(archive, shape.unwrap(), fps)?
                    } else {
                        Vec::new()
                    },
                    hidden: shape
                        .map(|s| archive.hidden(s, 0.))
                        .transpose()?
                        .flatten()
                        .unwrap_or(hidden),
                });
                Some(i)
            }
            schema if geometry_schema(schema) => {
                let geometry = archive.geometry(object, 0., false, None)?;
                let camera = matches!(geometry.geometry, Geometry::Camera(_));
                let i = self.items.len();
                self.items.push(Item {
                    name: object.name.into(),
                    shape_name: object.name.into(),
                    path: path.into(),
                    archive_parent: parent,
                    xform: None,
                    geometry: Some(geometry),
                    visibility: visibility_keys(archive, path, fps)?,
                    camera_samples: if camera {
                        camera_samples(archive, object, fps)?
                    } else {
                        Vec::new()
                    },
                    hidden,
                });
                Some(i)
            }
            None if path.is_empty() => parent,
            Some(Schema::FaceSet) => return Ok(()),
            _ => {
                self.warnings.push(format!(
                    "Object '{path}': unsupported Alembic schema '{}'",
                    ba_alembic::metadata(object.metadata, "schema").unwrap_or("untyped")
                ));
                parent
            }
        };
        for child in children {
            if folded != Some(child.name) {
                self.visit(
                    archive,
                    child,
                    &format!("{path}/{}", child.name),
                    next_parent,
                    hidden,
                    scale,
                    fps,
                    depth + 1,
                )?;
            }
        }
        Ok(())
    }
}
fn visibility_keys(
    a: &Archive<'_>,
    mut path: &str,
    fps: f64,
) -> ba_alembic::Result<Vec<(f64, Vec<f32>)>> {
    let mut stack = Vec::new();
    let mut times = Vec::new();
    while !path.is_empty() {
        let o = a.object(path)?;
        stack.push(o);
        let samples = a.visibility_sample_times(o)?;
        let stop = samples.is_empty() && a.hidden(o, 0.)?.is_some();
        if times.len() + samples.len() > 1 << 19 {
            return Err(ba_alembic::Error::Invalid(
                "too many animated visibility samples",
            ));
        }
        times.extend(samples);
        if stop {
            break;
        }
        path = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    }
    times.sort_unstable_by(f64::total_cmp);
    times.dedup();
    let mut out = Vec::new();
    let mut previous = None;
    for t in times {
        let mut hidden = false;
        for &o in &stack {
            if let Some(value) = a.hidden(o, t)? {
                hidden = value;
                break;
            }
        }
        if previous != Some(hidden) {
            out.push((t * fps, vec![f32::from(u8::from(hidden))]));
            previous = Some(hidden);
        }
    }
    Ok(out)
}
fn geometry_schema(schema: Option<Schema>) -> bool {
    matches!(
        schema,
        Some(Schema::PolyMesh | Schema::SubD | Schema::Curves | Schema::Points | Schema::Camera)
    )
}

fn camera_fields(c: &[f64; 16]) -> [(&'static str, f64); 9] {
    [
        ("lens", c[0]),
        ("sensor_width", c[1] * 10.),
        ("sensor_height", c[3] * 10.),
        ("shift_x", c[2] / c[1]),
        ("shift_y", c[4] / c[1]),
        ("clip_start", c[14].max(0.1)),
        ("clip_end", c[15]),
        ("dof.focus_distance", c[11]),
        ("dof.aperture_fstop", c[10]),
    ]
}
fn camera_samples(
    a: &Archive<'_>,
    o: Object<'_>,
    fps: f64,
) -> ba_alembic::Result<Vec<(f64, [f64; 16])>> {
    let times = a.camera_sample_times(o)?;
    times
        .into_iter()
        .map(|t| {
            let sample = a.geometry(o, t, false, None)?;
            let Geometry::Camera(data) = sample.geometry else {
                return Err(ba_alembic::Error::Invalid("not a camera sample"));
            };
            Ok((t * fps, data))
        })
        .collect()
}
fn camera_data(
    engine: &mut NativeEngine,
    name: &str,
    c: &[f64; 16],
    samples: &[(f64, [f64; 16])],
) -> DomResult<Handle> {
    let data = engine.create(Kind::Camera, name)?;
    for (i, (key, value)) in camera_fields(c).into_iter().enumerate() {
        if !value.is_finite() {
            return Err(ShimError::invalid(format!(
                "Alembic camera '{name}': invalid {key}"
            )));
        }
        engine.set_json(data, key, json!(value))?;
        if samples.len() > 1 && samples.iter().any(|(_, c)| camera_fields(c)[i].1 != value) {
            let keys = samples
                .iter()
                .map(|(f, c)| (*f, vec![camera_fields(c)[i].1 as f32]))
                .collect::<Vec<_>>();
            engine.keyframes_insert(data, key, &keys)?;
        }
    }
    Ok(data)
}

fn scalar(a: &Attribute) -> Option<&[f32]> {
    match &a.values {
        Values::Floats(v) if a.extent == 1 => Some(v),
        _ => None,
    }
}
use ba_core::blend_bridge::alembic::radii as widths;
fn point_data(
    engine: &mut NativeEngine,
    name: &str,
    p: ba_alembic::Points,
    warnings: &mut Vec<String>,
) -> DomResult<Handle> {
    let data = engine.create(Kind::PointCloud, name)?;
    let radius = widths(p.widths.as_ref(), p.positions.len(), &[]);
    let mut scalars = Vec::new();
    if !radius.is_empty() {
        scalars.push(("radius", radius.as_slice()));
    }
    let mut velocity = &[][..];
    for a in &p.attributes {
        if let Some(v) = scalar(a)
            && v.len() == p.positions.len()
            && !matches!(a.name.as_str(), "position" | "radius")
        {
            scalars.push((a.name.as_str(), v));
        } else if a.name == "velocity"
            && a.extent == 3
            && let Values::Floats(v) = &a.values
            && v.len() == p.positions.len() * 3
        {
            velocity = v.as_chunks::<3>().0;
        } else {
            warnings.push(format!(
                "Object '{name}': unsupported Alembic point parameter '{}'",
                a.name
            ));
        }
    }
    engine.pointcloud_upload(data, &p.positions, velocity, &scalars, None)?;
    Ok(data)
}
fn mesh_data(
    engine: &mut NativeEngine,
    name: &str,
    m: ba_alembic::Mesh,
    warnings: &mut Vec<String>,
) -> DomResult<Handle> {
    let materials = m
        .face_sets
        .iter()
        .map(|(name, _)| {
            if let Ok(material) = engine.find(Kind::Material, name) {
                Ok(Some(material))
            } else {
                engine.create(Kind::Material, name).map(Some)
            }
        })
        .collect::<DomResult<Vec<_>>>()?;
    let (mut mesh, attrs, notes) = ba_core::blend_bridge::alembic::mesh_from_sample(m);
    let colors = std::mem::take(&mut mesh.colors);
    warnings.extend(
        notes
            .into_iter()
            .map(|note| format!("Object '{name}': {note}")),
    );
    let data = engine.mesh_from_polygon_result(name, &mesh, mesh.old, &materials)?;
    for layer in colors {
        // Blender's cache reader writes BYTE_COLOR on the corner domain. A
        // FLOAT_COLOR with the same name prevents it from acquiring the span.
        let bytes: Vec<_> = layer
            .values
            .into_iter()
            .flat_map(ba_core::blend_bridge::alembic::mesh_color_bytes)
            .collect();
        engine.mesh_attribute_set(
            data,
            &layer.name,
            MeshAttributeDomain::Corner,
            MeshAttributeType::ByteColor,
            MeshAttributeValues::Bytes(&bytes),
        )?;
    }
    use ba_blend::mesh::{AttributeValues as A, MeshDomain};
    for a in attrs {
        let Some(domain) = MeshAttributeDomain::from_name(a.domain.as_str()) else {
            continue;
        };
        if matches!(
            a.name.as_str(),
            "position" | "material_index" | "custom_normal" | "sharp_face" | "sharp_edge"
        ) || a.name.starts_with('.')
        {
            warnings.push(format!(
                "Object '{name}': Alembic parameter '{}' is reserved in Blender",
                a.name
            ));
            continue;
        }
        let len = match a.domain {
            MeshDomain::Point => mesh.positions.len(),
            MeshDomain::Corner => mesh.corner_verts.len(),
            MeshDomain::Face => mesh.face_count(),
            MeshDomain::Edge => mesh.edges.len(),
            _ => 0,
        };
        let key = &a.name;
        let float = |v: &[f32], width| -> Vec<f32> {
            if a.single {
                v.iter().copied().cycle().take(len * width).collect()
            } else {
                v.to_vec()
            }
        };
        match a.values {
            A::Float(v) => engine.mesh_attribute_set(
                data,
                key,
                domain,
                MeshAttributeType::Float,
                MeshAttributeValues::Floats(&float(&v, 1)),
            )?,
            A::Vector(v) => engine.mesh_attribute_set(
                data,
                key,
                domain,
                MeshAttributeType::FloatVector,
                MeshAttributeValues::Floats(&float(v.as_flattened(), 3)),
            )?,
            A::Int(v) => {
                let out = if a.single { vec![v[0]; len] } else { v };
                engine.mesh_attribute_set(
                    data,
                    key,
                    domain,
                    MeshAttributeType::Int,
                    MeshAttributeValues::Ints(&out),
                )?;
            }
            A::Bool(v) => {
                let out: Vec<_> = if a.single {
                    vec![i32::from(v[0]); len]
                } else {
                    v.into_iter().map(i32::from).collect()
                };
                engine.mesh_attribute_set(
                    data,
                    key,
                    domain,
                    MeshAttributeType::Bool,
                    MeshAttributeValues::Ints(&out),
                )?;
            }
        }
    }
    Ok(data)
}
fn relative(path: &Path, doc: &str) -> String {
    let base = Path::new(doc).parent().filter(|p| p.is_absolute());
    if let Some(base) = base
        && let Ok(rel) = path.strip_prefix(base)
    {
        format!("//{}", rel.to_string_lossy())
    } else {
        path.to_string_lossy().into_owned()
    }
}
fn sequence_range(path: &Path) -> Option<(f64, f64)> {
    let stem = path.file_stem()?.to_str()?;
    let prefix = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    if prefix.len() == stem.len() {
        return None;
    }
    let width = stem.len() - prefix.len();
    let mut min = i32::MAX;
    let mut max = i32::MIN;
    for entry in std::fs::read_dir(path.parent()?)
        .ok()?
        .take(1 << 20)
        .flatten()
    {
        let other = entry.path();
        if other.extension() != path.extension() {
            continue;
        }
        let Some(name) = other
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix(prefix))
            .filter(|s| s.len() == width)
        else {
            continue;
        };
        if let Ok(v) = name.parse::<i32>() {
            min = min.min(v);
            max = max.max(v);
        }
    }
    (min <= max).then_some((f64::from(min), f64::from(max)))
}
fn import_path(
    ctx: &mut NativeContext<'_>,
    path: PathBuf,
    params: &Value,
) -> Result<Value, CommandError> {
    let started = Instant::now();
    let scale = number(params, "scale", 1., 0.0001, 1000.)?;
    let always = flag(params, "always_add_cache_reader", false)?;
    let sequence = flag(params, "is_sequence", false)?;
    let set_range = flag(params, "set_frame_range", true)?;
    let relative_path = flag(params, "relative_path", true)?;
    let _ = flag(params, "validate_meshes", false)?; // Index/length validation is unconditional for memory safety.
    let parse_error =
        |e: ba_alembic::Error| failed(format!("Cannot import '{}': {e}", path.display()));
    let bytes = ba_alembic::read_file(&path).map_err(parse_error)?;
    let fps = super::animation::fps(ctx.engine)?;
    let archive = Archive::parse(&bytes).map_err(parse_error)?;
    let Plan {
        items,
        mut warnings,
        time_range,
        ..
    } = Plan::read(&archive, scale, fps).map_err(parse_error)?;
    let has_range = if sequence {
        sequence_range(&path)
    } else {
        time_range.map(|(a, b)| ((a * fps).round(), (b * fps).round()))
    };
    let cache_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Alembic");
    let cache_path = if relative_path {
        relative(&path, &ctx.engine.file_path())
    } else {
        path.to_string_lossy().into_owned()
    };
    let mut datablocks = BTreeMap::<&str, Vec<String>>::new();
    ctx.engine.transaction(|e| {
        let mut objects = Vec::with_capacity(items.len());
        let mut cache = None;
        let mut get_cache = |e: &mut NativeEngine,
                             datablocks: &mut BTreeMap<&str, Vec<String>>|
         -> DomResult<Handle> {
            if let Some(h) = cache {
                return Ok(h);
            }
            let h = e.create(Kind::CacheFile, &scene::id_name(e, cache_name, "Alembic"))?;
            e.set_json(h, "filepath", json!(cache_path))?;
            e.set_json(h, "scale", json!(scale))?;
            e.set_json(h, "is_sequence", json!(sequence))?;
            e.set_json(h, "velocity_name", json!(".velocities"))?;
            e.set_json(h, "velocity_unit", json!("SECOND"))?;
            datablocks
                .entry("cache_files")
                .or_default()
                .push(e.value(h)?.id_name().into());
            cache = Some(h);
            Ok(h)
        };
        if !items.is_empty() {
            get_cache(e, &mut datablocks)?;
        }
        for item in items {
            let name = scene::id_name(e, &item.name, "Alembic Object");
            let data_name = scene::id_name(e, &item.shape_name, "Alembic Shape");
            let mut deform = false;
            let mut subd = None;
            let mut camera = false;
            let mut data = None;
            if let Some(sample) = item.geometry {
                warnings.extend(
                    sample
                        .warnings
                        .into_iter()
                        .map(|w| format!("Object '{name}': {w}")),
                );
                deform = sample.animated || always || sequence;
                let (id, group) = match sample.geometry {
                    Geometry::Mesh(m) => {
                        subd = m.subdivision.clone();
                        (mesh_data(e, &data_name, m, &mut warnings)?, "meshes")
                    }
                    Geometry::Curves(c) => {
                        let (data, needs_archive) = curves::data(e, &data_name, c, &mut warnings)?;
                        deform |= needs_archive;
                        (data, "hair_curves")
                    }
                    Geometry::Points(p) => {
                        (point_data(e, &data_name, p, &mut warnings)?, "pointclouds")
                    }
                    Geometry::Camera(c) => {
                        camera = true;
                        deform = false;
                        (
                            camera_data(e, &data_name, &c, &item.camera_samples)?,
                            "cameras",
                        )
                    }
                };
                datablocks
                    .entry(group)
                    .or_default()
                    .push(e.value(id)?.id_name().into());
                data = Some(id);
            }
            let object = e.create_object(&name, data)?;
            let parent = item
                .archive_parent
                .filter(|_| item.xform.is_none_or(|x| x.inherits))
                .map(|i| objects[i]);
            if let Some(p) = parent {
                e.set_ptr(object, "parent", Some(p))?;
            }
            if let Some(x) = item.xform {
                if let Some((l, r, s)) = scene::decompose(x.matrix.as_mat4()) {
                    e.set_vec(object, "location", &l)?;
                    e.set_vec(object, "rotation_euler", &r)?;
                    e.set_vec(object, "scale", &s)?;
                } else {
                    warnings.push(format!(
                        "Object '{name}': static Xform shear is represented by Transform Cache"
                    ));
                }
                if parent.is_some_and(|p| e.value(p).is_ok_and(|v| v.int("type") == 11)) {
                    e.set_vec(
                        object,
                        "matrix_parent_inverse",
                        &Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2).to_cols_array(),
                    )?;
                }
                if x.animated
                    || always
                    || sequence
                    || scene::decompose(x.matrix.as_mat4()).is_none()
                {
                    let cache = get_cache(e, &mut datablocks)?;
                    let c = e.create_constraint(object, "TRANSFORM_CACHE", "Transform Cache")?;
                    e.set_ptr(c, "cache_file", Some(cache))?;
                    e.set_json(c, "object_path", json!(item.path))?;
                }
            }
            for property in ["hide_render", "hide_viewport"] {
                if item.hidden {
                    e.set_json(object, property, json!(true))?;
                }
                if item.visibility.len() > 1 {
                    e.keyframes_insert(object, property, &item.visibility)?;
                }
            }
            if deform {
                let cache = get_cache(e, &mut datablocks)?;
                let m = e.create_modifier(object, "MESH_SEQUENCE_CACHE", "Mesh Sequence Cache")?;
                e.set_ptr(m, "cache_file", Some(cache))?;
                e.set_json(m, "object_path", json!(item.path))?;
                e.set_json(m, "use_vertex_interpolation", json!(true))?;
                e.set_json(m, "velocity_scale", json!(1.))?;
            }
            if let Some(subd) = subd {
                if !subd.holes.is_empty() {
                    e.idprop_set(object, "alembic_subd_holes", json!(subd.holes))?;
                }
                let modifier = e.create_modifier(object, "SUBSURF", "Subdivision")?;
                e.set_json(modifier, "use_creases", json!(true))?;
                if let Some([levels, render_levels]) = subd.levels {
                    e.set_json(modifier, "levels", json!(levels.clamp(0, 11)))?;
                    e.set_json(modifier, "render_levels", json!(render_levels.clamp(0, 11)))?;
                }
                if let Some(boundary) = subd.boundary {
                    let mode = if boundary == 1 {
                        "PRESERVE_CORNERS"
                    } else {
                        "ALL"
                    };
                    e.set_json(modifier, "boundary_smooth", json!(mode))?;
                }
                if let Some(uv) = subd.face_varying_boundary {
                    let mode = match uv {
                        0 => "NONE",
                        1 if subd.propagate_corners.unwrap_or(0) > 0 => {
                            "PRESERVE_CORNERS_JUNCTIONS_AND_CONCAVE"
                        }
                        1 => "PRESERVE_CORNERS",
                        2 => "ALL",
                        _ => "PRESERVE_BOUNDARIES",
                    };
                    e.set_json(modifier, "uv_smooth", json!(mode))?;
                }
            }
            if camera {
                let scene = e.active_scene()?;
                if e.ptr(scene, "camera")?.is_none() {
                    e.set_ptr(scene, "camera", Some(object))?;
                }
            }
            datablocks
                .entry("objects")
                .or_default()
                .push(e.value(object)?.id_name().into());
            objects.push(object);
        }
        if set_range && let Some((start, end)) = has_range {
            let scene = e.active_scene()?;
            e.set_json(scene, "frame_start", json!(start as i32))?;
            e.set_json(scene, "frame_end", json!(end as i32))?;
            e.frame_set(start as i32)?;
        }
        if !objects.is_empty() {
            e.select(&objects, objects.last().copied())?;
        }
        Ok(())
    })?;
    let objects = datablocks.get("objects").cloned().unwrap_or_default();
    let loaded = objects.len();
    Ok(
        json!({"path":path,"datablocks":datablocks,"objects":objects,"loaded_count":loaded,"warnings":warnings,"link":false,"override":false,"shadowed":[],"libraries":super::library::linked_libraries(ctx.engine),"elapsed_ms":elapsed_ms(started)}),
    )
}
pub(super) fn import(
    ctx: &mut NativeContext<'_>,
    path: PathBuf,
    params: &Value,
) -> Result<Value, CommandError> {
    import_path(ctx, path, params)
}
fn number(p: &Value, k: &str, default: f64, min: f64, max: f64) -> Result<f64, CommandError> {
    match p.get(k) {
        None => Ok(default),
        Some(v) => v
            .as_f64()
            .filter(|v| (*v >= min) && (*v <= max))
            .ok_or_else(|| {
                invalid(
                    format!("Invalid Alembic {k}"),
                    format!("Choose a number from {min} through {max}."),
                )
            }),
    }
}
