use super::{NativeContext, elapsed_ms, failed, flag, invalid, scene};
use ba_alembic::{Archive, Attribute, Geometry, Object, Schema, Scope, Transform, Values};
use ba_core::dom::{
    Handle, Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, MeshPublish, NativeEngine,
    Result as DomResult, ShimError, WrittenMesh, mesh::MeshGeometry,
};
use ba_protocol::CommandError;
use glam::Mat4;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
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
}

enum Visit<'a> {
    Enter(Object<'a>, Option<usize>, bool),
    Leave(Option<usize>, usize),
}
impl Plan {
    fn read(archive: &Archive<'_>, scale: f64, fps: f64) -> ba_alembic::Result<Self> {
        let mut plan = Self {
            items: Vec::new(),
            warnings: Vec::new(),
            time_range: archive.time_range(),
        };
        let mut stack = vec![Visit::Enter(archive.top(), None, false)];
        let mut ancestors = HashSet::new();
        let mut path = String::new();
        let allocation = |_| ba_alembic::Error::Invalid("archive hierarchy allocation failed");
        while let Some(visit) = stack.pop() {
            match visit {
                Visit::Enter(object, parent, hidden) => {
                    let id = object.group_id();
                    if let Some(id) = id {
                        ancestors.try_reserve(1)
                            .map_err(|_| ba_alembic::Error::Invalid("archive ancestry allocation failed"))?;
                        if !ancestors.insert(id) {
                            return Err(ba_alembic::Error::Invalid("cyclic object hierarchy"));
                        }
                    }
                    let len = path.len();
                    if !object.name.is_empty() {
                        path.try_reserve(object.name.len().checked_add(1)
                            .ok_or(ba_alembic::Error::Invalid("object path length overflow"))?)
                            .map_err(allocation)?;
                        path.push('/');
                        path.push_str(object.name);
                    }
                    let (parent, hidden, folded, children) = plan.visit(archive, object, &path, parent, hidden, scale, fps)?;
                    stack.try_reserve(children.len().checked_add(1)
                        .ok_or(ba_alembic::Error::Invalid("archive hierarchy length overflow"))?)
                        .map_err(allocation)?;
                    stack.push(Visit::Leave(id, len));
                    stack.extend(children.into_iter().rev().filter(|child| folded != Some(child.name))
                        .map(|child| Visit::Enter(child, parent, hidden)));
                }
                Visit::Leave(id, len) => {
                    if let Some(id) = id {
                        ancestors.remove(&id);
                    }
                    path.truncate(len);
                }
            }
        }
        Ok(plan)
    }
    fn visit<'a>(
        &mut self,
        archive: &Archive<'a>,
        object: Object<'a>,
        path: &str,
        parent: Option<usize>,
        hidden: bool,
        scale: f64,
        fps: f64,
    ) -> ba_alembic::Result<(Option<usize>, bool, Option<&'a str>, Vec<Object<'a>>)> {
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
                let x = archive.transform(path, 0., camera, scale)?;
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
            Some(Schema::FaceSet) => return Ok((parent, hidden, None, Vec::new())),
            _ => {
                self.warnings.push(format!(
                    "Object '{path}': unsupported Alembic schema '{}'",
                    ba_alembic::metadata(object.metadata, "schema").unwrap_or("untyped")
                ));
                parent
            }
        };
        Ok((next_parent, hidden, folded, children))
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
        times.try_reserve(samples.len())
            .map_err(|_| ba_alembic::Error::Invalid("visibility sample allocation failed"))?;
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
fn camera_samples<'a>(
    a: &Archive<'a>,
    o: Object<'a>,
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
use ba_blend::mesh::MeshDomain;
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
fn plain_mesh(mesh: &ba_alembic::Mesh) -> bool {
    mesh.face_sets.is_empty() && mesh.normals.is_none() && mesh.uv.is_none()
        && mesh.attributes.is_empty() && mesh.subdivision.is_none()
}

fn mesh_data(
    engine: &mut NativeEngine,
    name: &str,
    m: ba_alembic::Mesh,
    warnings: &mut Vec<String>,
) -> DomResult<Handle> {
    if plain_mesh(&m) {
        // The typed geometry writer builds the edge columns while installing
        // this mesh; there's no normal or crease layer that needs them sooner.
        let mut face_offsets = Vec::with_capacity(m.counts.len() + 1);
        face_offsets.push(0);
        let mut end = 0;
        for count in m.counts {
            end += count as i32;
            face_offsets.push(end);
        }
        let data = engine.create(Kind::Mesh, name)?;
        engine.mesh_replace_owned(data, MeshGeometry {
            positions: m.positions,
            corner_verts: bytemuck::allocation::cast_vec(m.indices),
            face_offsets,
            ..MeshGeometry::default()
        }, false)?;
        return Ok(data);
    }
    let materials = m
        .face_sets
        .iter()
        .map(|(name, _)| {
            if let Ok(material) = engine.find(Kind::Material, name) {
                Ok(Some(material))
            } else {
                engine.create_bare_material(name).map(Some)
            }
        })
        .collect::<DomResult<Vec<_>>>()?;
    let columns = ba_core::dom::file_phase("alembic.columns");
    let (mut mesh, attrs, notes) = ba_core::blend_bridge::alembic::mesh_from_sample(m);
    let colors = std::mem::take(&mut mesh.colors);
    // Blender's reader stores file normals as custom normals, which also marks
    // the edges they split.
    let normals = mesh.custom_normals.take().and_then(|normals| match normals {
        ba_blend::mesh::CustomNormals::Float(MeshDomain::Corner, v) => Some((v, false)),
        ba_blend::mesh::CustomNormals::Float(MeshDomain::Point, v) => Some((v, true)),
        ba_blend::mesh::CustomNormals::Float(MeshDomain::Face, v) => Some((
            mesh.face_offsets
                .windows(2)
                .zip(v)
                .flat_map(|(w, n)| std::iter::repeat_n(n, (w[1] - w[0]) as usize))
                .collect(),
            false,
        )),
        _ => None,
    });
    warnings.extend(
        notes
            .into_iter()
            .map(|note| format!("Object '{name}': {note}")),
    );
    if let Some((values, from_vertices)) = normals {
        // The cache reader already built the validated cage and its edge
        // indices. Encode on that cage rather than reading it back from SDNA.
        let (packed, sharp) = mesh.encode_corner_normals(&values, from_vertices)
            .map_err(|error| ShimError::invalid(error.to_string()))?;
        mesh.sharp_edge = sharp.into();
        mesh.custom_normals = Some(ba_blend::mesh::CustomNormals::Encoded(MeshDomain::Corner, packed));
    }
    let (points, corners, faces, edges) = (mesh.positions.len(), mesh.corner_verts.len(), mesh.face_count(), mesh.edges.len());
    drop(columns);
    let data = engine.mesh_from_polygon_result_owned(name, mesh, &materials)?;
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
    use ba_blend::mesh::AttributeValues as A;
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
            MeshDomain::Point => points,
            MeshDomain::Corner => corners,
            MeshDomain::Face => faces,
            MeshDomain::Edge => edges,
            _ => 0,
        };
        let key = &a.name;
        let expand_floats = |values: Vec<f32>, count| {
            if a.single { values.iter().copied().cycle().take(count).collect() } else { values }
        };
        match a.values {
            A::Float(v) => engine.mesh_attribute_set_owned_floats(
                data,
                key,
                domain,
                MeshAttributeType::Float,
                expand_floats(v, len),
            )?,
            A::Vector(v) => engine.mesh_attribute_set_owned_floats(
                data,
                key,
                domain,
                MeshAttributeType::FloatVector,
                expand_floats(bytemuck::allocation::cast_vec(v), 3 * len),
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
        return Some((0., 0.));
    }
    let mut frames = Vec::new();
    for entry in std::fs::read_dir(path.parent()?).ok()?.flatten() {
        let other = entry.path();
        if other.extension() != path.extension() {
            continue;
        }
        if let Some(name) = other.file_stem().and_then(|s| s.to_str()).filter(|s| s.starts_with(prefix)) {
            let fixed = name.trim_end_matches(|c: char| c.is_ascii_digit());
            frames.push(name[fixed.len()..].parse::<i32>().unwrap_or(0));
        }
    }
    frames.sort_unstable();
    let start = *frames.first()?;
    let end = frames.iter().copied().enumerate().take_while(|&(index, frame)| {
        i64::from(frame) == i64::from(start) + index as i64
    }).last()?.1;
    Some((f64::from(start), f64::from(end)))
}
#[test]
fn parity_files_alembic_sequence_stops_at_first_gap() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["water0003.abc", "water0004.abc", "water0006.abc", "other0001.abc", "water0002.usd"] {
        std::fs::File::create(dir.path().join(name)).unwrap();
    }
    assert_eq!(sequence_range(&dir.path().join("water0006.abc")), Some((3., 4.)));
    assert_eq!(sequence_range(&dir.path().join("water.abc")), Some((0., 0.)));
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
    let io = ba_core::dom::file_phase("alembic.read");
    let bytes = ctx.files.read_input(&path)?;
    drop(io);
    let fps = super::animation::fps(ctx.engine)?;
    let decode = ba_core::dom::file_phase("alembic.decode");
    let archive = Archive::parse(&bytes).map_err(parse_error)?;
    let Plan {
        items,
        mut warnings,
        time_range,
        ..
    } = Plan::read(&archive, scale, fps).map_err(parse_error)?;
    drop(decode);
    let _install = ba_core::dom::file_phase("alembic.install");
    let has_range = if sequence {
        Some(sequence_range(&path).ok_or_else(|| failed("Unable to determine ABC sequence length"))?)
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
    let mut items: Vec<_> = items.into_iter().enumerate().collect();
    // Blender allocates IDs by the case-insensitive full archive path, not traversal order.
    items.sort_by(|(_, a), (_, b)| {
        a.path.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.path.bytes().map(|c| c.to_ascii_lowercase()))
    });
    let mut datablocks = BTreeMap::<&str, Vec<String>>::new();
    let plain = !always && !sequence && !(set_range && has_range.is_some())
        && items.iter().all(|(_, item)| item.visibility.len() <= 1
            && item.xform.is_none_or(|x| !x.animated && scene::decompose(x.matrix.as_mat4()).is_some())
            && item.geometry.as_ref().is_none_or(|sample| !sample.animated
                && matches!(&sample.geometry, Geometry::Mesh(mesh) if plain_mesh(mesh))));
    let write = |e: &mut NativeEngine| {
        let mut written = Vec::new();
        let mut objects = vec![None; items.len()];
        let mut selection = Vec::with_capacity(items.len());
        let mut parents = Vec::new();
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
        for (index, item) in items {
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
                if plain {
                    written.push(WrittenMesh { mesh: id, typed: e.mesh_write_is_typed(id), new: true });
                }
                datablocks
                    .entry(group)
                    .or_default()
                    .push(e.value(id)?.id_name().into());
                data = Some(id);
            }
            let object = e.create_object(&name, data)?;
            if let Some(parent) = item.archive_parent.filter(|_| item.xform.is_none_or(|x| x.inherits)) {
                parents.push((object, parent, item.xform.is_some()));
            }
            let mut needs_transform_cache = always;
            if let Some(x) = item.xform {
                if let Some((l, r, s)) = scene::decompose(x.matrix.as_mat4()) {
                    e.set_vec(object, "location", &l)?;
                    e.set_vec(object, "rotation_euler", &r)?;
                    e.set_vec(object, "scale", &s)?;
                } else {
                    needs_transform_cache = true;
                    warnings.push(format!(
                        "Object '{name}': static Xform shear is represented by Transform Cache"
                    ));
                }
                needs_transform_cache |= x.animated;
            }
            if needs_transform_cache {
                let cache = get_cache(e, &mut datablocks)?;
                let c = e.create_constraint(object, "TRANSFORM_CACHE", "Transform Cache")?;
                e.set_ptr(c, "cache_file", Some(cache))?;
                e.set_json(c, "object_path", json!(item.path))?;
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
            objects[index] = Some(object);
            selection.push(object);
        }
        for (object, index, has_xform) in parents {
            let parent = objects[index].expect("every archive item has an object");
            e.set_ptr(object, "parent", Some(parent))?;
            if has_xform && e.value(parent)?.int("type") == 11 {
                e.set_vec(
                    object,
                    "matrix_parent_inverse",
                    &Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2).to_cols_array(),
                )?;
            }
        }
        if set_range && let Some((start, end)) = has_range {
            let scene = e.active_scene()?;
            e.set_json(scene, "frame_start", json!(start as i32))?;
            e.set_json(scene, "frame_end", json!(end as i32))?;
            e.frame_set(start as i32)?;
        }
        if !selection.is_empty() {
            e.select(&selection, selection.last().copied())?;
        }
        Ok(MeshPublish { value: (), meshes: written, objects: selection })
    };
    ctx.engine.transaction(|e| {
        if plain { e.publish_meshes(write) } else { write(e).map(|done| done.value) }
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
