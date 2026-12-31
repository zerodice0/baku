//! Convert Alembic's polygon samples to native topology and typed Blender attributes.
use ba_alembic::{Archive, Attribute, Geometry, Scope, Values};
use ba_blend::{
    Blend, Value,
    mesh::{
        AttributeValues, ColorAttribute, CustomNormals, Float2Attribute, GenericAttribute, Mesh,
        MeshDomain,
    },
};
use glam::Mat4;
use rustc_hash::FxHashMap;
use std::path::Path;

/// Blender's Alembic mesh reader stores normalized RGB as byte colors in sRGB space.
fn mesh_color_linear(x: f32) -> f32 {
    let x = (x.clamp(0., 1.) * 255.).round() / 255.;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}
pub fn mesh_color_bytes(rgba: [f32; 4]) -> [u8; 4] {
    std::array::from_fn(|i| {
        let x = rgba[i].clamp(0., 1.);
        let x = if i == 3 {
            x
        } else if x <= 0.0031308 {
            x * 12.92
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        };
        (x * 255.).round() as u8
    })
}
pub fn mesh_from_sample(sample: ba_alembic::Mesh) -> (Mesh, Vec<GenericAttribute>, Vec<String>) {
    let mut mesh = Mesh {
        positions: sample.positions.into(),
        corner_verts: bytemuck::allocation::cast_vec(sample.indices).into(),
        face_offsets: Vec::with_capacity(sample.counts.len() + 1).into(),
        ..Default::default()
    };
    let corner_count = mesh.corner_verts.len();
    let capacity = (corner_count / 2).min(mesh.positions.len().saturating_mul(3));
    mesh.edges.reserve(capacity);
    mesh.corner_edges.reserve(corner_count);
    let mut edge_map = FxHashMap::with_capacity_and_hasher(capacity, Default::default());
    mesh.face_offsets.push(0);
    let mut start = 0;
    for count in sample.counts {
        let end = start + count as usize;
        let face = &mesh.corner_verts[start..end];
        for (&a, &b) in face.iter().zip(face.iter().cycle().skip(1)) {
            let edge = if a < b { [a, b] } else { [b, a] };
            let i = *edge_map.entry(edge).or_insert_with(|| {
                let i = mesh.edges.len() as i32;
                mesh.edges.push(edge);
                i
            });
            mesh.corner_edges.push(i);
        }
        mesh.face_offsets.push(end as i32);
        start = end;
    }
    // Only subdivision creases need the edge lookup after constructing the topology.
    let edge_map = sample.subdivision.as_ref().is_some_and(|subd| !subd.edges.is_empty())
        .then_some(edge_map);
    if let Some(normals) = sample.normals {
        if normals.extent == 3
            && let Values::Floats(values) = normals.values
            && !values.is_empty()
        {
            let domain = domain(normals.scope);
            if matches!(
                domain,
                MeshDomain::Point | MeshDomain::Corner | MeshDomain::Face
            ) && normals.scope != Scope::Constant
            {
                let values = bytemuck::allocation::try_cast_vec(values)
                    .unwrap_or_else(|(_, values)| values.as_chunks::<3>().0.to_vec());
                mesh.custom_normals = Some(CustomNormals::Float(domain, values));
            } else if let Some(&normal) = values.as_chunks::<3>().0.first() {
                mesh.custom_normals = Some(CustomNormals::Float(
                    MeshDomain::Corner,
                    vec![normal; mesh.corner_verts.len()],
                ));
            }
        }
    }
    if let Some(uv) = sample.uv {
        if let Values::Floats(values) = uv.values
            && uv.extent == 2
            && !values.is_empty()
        {
            let uv_data = values.as_chunks::<2>().0;
            let data = match uv.scope {
                Scope::FaceVarying => bytemuck::allocation::try_cast_vec(values)
                    .unwrap_or_else(|(_, values)| values.as_chunks::<2>().0.to_vec()),
                Scope::Vertex | Scope::Varying => mesh
                    .corner_verts
                    .iter()
                    .map(|&i| uv_data[i as usize])
                    .collect(),
                Scope::Uniform => (0..mesh.face_count())
                    .flat_map(|i| {
                        std::iter::repeat_n(
                            uv_data[i],
                            (mesh.face_offsets[i + 1] - mesh.face_offsets[i]) as usize,
                        )
                    })
                    .collect(),
                Scope::Constant => vec![uv_data[0]; mesh.corner_verts.len()],
            };
            mesh.uvs = data.into();
            let layer = Float2Attribute {
                name: if uv.name == "uv" {
                    "UVMap".into()
                } else {
                    uv.name
                },
                domain: MeshDomain::Corner,
                values: mesh.uvs.clone(),
            };
            mesh.uv_maps.push(layer.clone());
            mesh.float2_attributes.push(layer);
        }
    }
    if !sample.face_sets.is_empty() {
        mesh.material_indices.resize(mesh.face_count(), 0);
        for (slot, (_, faces)) in sample.face_sets.into_iter().enumerate() {
            for face in faces {
                mesh.material_indices[face as usize] = slot as i32;
            }
        }
    }
    let mut generic = Vec::new();
    let warnings = Vec::new();
    if let Some(subd) = sample.subdivision {
        let weight = |sharp: f32| (sharp * 0.1).max(0.).sqrt().min(1.);
        if let Some(edge_map) = edge_map {
            let mut weights = vec![0.; mesh.edges.len()];
            for ([a, b], sharpness) in subd.edges {
                let key = if a < b {
                    [a as i32, b as i32]
                } else {
                    [b as i32, a as i32]
                };
                if let Some(&i) = edge_map.get(&key) {
                    weights[i as usize] = weight(sharpness);
                }
            }
            mesh.crease_edges = weights.clone().into();
            generic.push(GenericAttribute {
                name: "crease_edge".into(),
                domain: MeshDomain::Edge,
                values: AttributeValues::Float(weights),
                single: false,
            });
        }
        if !subd.corners.is_empty() {
            let mut weights = vec![0.; mesh.positions.len()];
            for (i, sharpness) in subd.corners {
                weights[i as usize] = weight(sharpness);
            }
            mesh.crease_vertices = weights.clone().into();
            generic.push(GenericAttribute {
                name: "crease_vert".into(),
                domain: MeshDomain::Point,
                values: AttributeValues::Float(weights),
                single: false,
            });
        }
    }
    for Attribute {
        name,
        scope,
        interpretation,
        extent,
        values,
    } in sample.attributes
    {
        if values.is_empty() {
            continue;
        }
        let domain = domain(scope);
        let single = scope == Scope::Constant;
        let count = match domain {
            MeshDomain::Point => mesh.positions.len(),
            MeshDomain::Face => mesh.face_count(),
            MeshDomain::Corner => mesh.corner_verts.len(),
            _ => 0,
        };
        // Blender's reader takes UV maps, colors and velocities; it skips
        // every other geometry parameter.
        let values = match (extent, values) {
            (2, Values::Floats(v)) if domain == MeshDomain::Corner && interpretation == "vector" => {
                let data = if single {
                    vec![v.as_chunks::<2>().0[0]; count]
                } else {
                    bytemuck::allocation::try_cast_vec(v)
                        .unwrap_or_else(|(_, values)| values.as_chunks::<2>().0.to_vec())
                };
                let layer = Float2Attribute {
                    name,
                    domain,
                    values: data.into(),
                };
                mesh.uv_maps.push(layer.clone());
                mesh.float2_attributes.push(layer);
                continue;
            }
            (3 | 4, Values::Floats(v)) if matches!(interpretation.as_str(), "rgb" | "rgba") => {
                let color = |i: usize| {
                    let start = i * extent as usize;
                    let p = &v[start..start + extent as usize];
                    let alpha =
                        (p.get(3).copied().unwrap_or(1.).clamp(0., 1.) * 255.).round() / 255.;
                    [
                        mesh_color_linear(p[0]),
                        mesh_color_linear(p[1]),
                        mesh_color_linear(p[2]),
                        alpha,
                    ]
                };
                let values = match scope {
                    Scope::Constant => vec![color(0); mesh.corner_verts.len()],
                    Scope::FaceVarying => (0..count).map(color).collect(),
                    Scope::Vertex | Scope::Varying => mesh
                        .corner_verts
                        .iter()
                        .map(|&i| color(i as usize))
                        .collect(),
                    Scope::Uniform => mesh
                        .face_offsets
                        .windows(2)
                        .enumerate()
                        .flat_map(|(i, offsets)| {
                            std::iter::repeat_n(color(i), (offsets[1] - offsets[0]) as usize)
                        })
                        .collect(),
                };
                mesh.colors.push(ColorAttribute {
                    name,
                    domain: MeshDomain::Corner,
                    values,
                });
                continue;
            }
            (3, Values::Floats(v)) if name == "velocity" && domain == MeshDomain::Point => {
                AttributeValues::Vector(bytemuck::allocation::try_cast_vec(v)
                    .unwrap_or_else(|(_, values)| values.as_chunks::<3>().0.to_vec()))
            }
            _ => continue,
        };
        generic.push(GenericAttribute {
            name,
            domain,
            values,
            single,
        });
    }
    (mesh, generic, warnings)
}
fn domain(scope: Scope) -> MeshDomain {
    match scope {
        Scope::FaceVarying => MeshDomain::Corner,
        Scope::Uniform => MeshDomain::Face,
        _ => MeshDomain::Point,
    }
}

pub(super) fn time(cache: Value<'_>, frame: f64, fps: f64) -> f64 {
    let frame = if cache.int("override_frame") != 0 {
        f64::from(cache.float("frame"))
    } else {
        frame
    };
    if cache.int("is_sequence") != 0 {
        frame
    } else {
        (frame - f64::from(cache.float("frame_offset"))) / fps
    }
}

pub(super) fn transform_cache(
    file: &Blend<'_>,
    dir: &Path,
    object: Value<'_>,
    constraint: Value<'_>,
    frame: f64,
    parent: Option<Mat4>,
) -> anyhow::Result<Mat4> {
    use super::eval::cache_geometry::{
        c_string, resolve_cache_file_path, saved_fps, substitute_sequence_frame,
    };
    use anyhow::{Context, ensure};
    let data = constraint
        .follow("data")
        .context("missing Transform Cache data")?;
    let cache = data.follow("cache_file").context("no CacheFile assigned")?;
    let raw = c_string(cache, "filepath");
    let time = time(cache, frame, saved_fps(file));
    let sequence = cache.int("is_sequence") != 0;
    let path = if sequence {
        substitute_sequence_frame(&raw, time as i32)
    } else {
        raw
    };
    let path = resolve_cache_file_path(&path, dir)
        .with_context(|| format!("missing cache file '{path}'"))?;
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    let usd = matches!(extension.as_str(), "usd" | "usda" | "usdc" | "usdz");
    ensure!(
        usd || extension == "abc",
        "unsupported Transform Cache format '{}'",
        path.display()
    );
    let object_path = c_string(data, "object_path");
    ensure!(
        !object_path.is_empty(),
        "Transform Cache object_path is empty"
    );
    if usd {
        // USD samples are keyed by time code, which is the frame.
        let time = if sequence { time } else { time * saved_fps(file) };
        let matrix = usd_transform(&path, &object_path, time, f64::from(cache.float("scale")))?;
        return Ok(parent.unwrap_or(Mat4::IDENTITY) * matrix);
    }
    let sample = with_cache_archive(cache, dir, &path, |archive| Ok(archive.transform(
        &object_path,
        time,
        object.int("type") == 11,
        f64::from(cache.float("scale")),
    )?))?;
    let mat = sample.matrix.as_mat4();
    // Blender composes with the parent even when the sample does not inherit.
    Ok(parent.unwrap_or(Mat4::IDENTITY) * mat)
}

fn usd_transform(path: &Path, object_path: &str, time: f64, scale: f64) -> anyhow::Result<Mat4> {
    use super::eval::cache_geometry::read_external_cache;
    use anyhow::Context;
    let bytes = read_external_cache(path).context("could not read USD cache")?;
    let root = path
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .context("missing USD cache directory")?;
    let load = |relative: &str| -> Result<Vec<u8>, String> {
        let child = root.join(relative).canonicalize().map_err(|e| e.to_string())?;
        if !child.starts_with(&root) {
            return Err(format!("USD cache reference '{relative}' escapes the cache directory"));
        }
        read_external_cache(&child).ok_or_else(|| format!("cannot read USD cache reference '{relative}'"))
    };
    ba_blend::mesh::usd::read_composed_transform(bytes, path, &load, object_path, time, scale)
        .map(|m| m.as_mat4())
        .map_err(anyhow::Error::msg)
}

pub(super) fn has_visible_layers(cache: Value<'_>) -> bool {
    cache.list("layers").any(|layer| layer.int("flag") & 1 == 0)
}

fn with_cache_archive<T>(
    cache: Value<'_>, base: &Path, path: &Path, sample: impl FnOnce(&Archive<'_>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    use super::eval::cache_geometry::{c_string, resolve_cache_file_path, mapped_ogawa};
    if !has_visible_layers(cache) {
        let bytes = ba_alembic::read_file(path)?;
        return sample(&Archive::parse(&bytes)?);
    }
    let archive = mapped_ogawa(path)?;
    let mut layers = Vec::new();
    for layer in cache.list("layers").filter(|layer| layer.int("flag") & 1 == 0) {
        let Some(path) = resolve_cache_file_path(&c_string(layer, "filepath"), base) else { continue; };
        layers.push(mapped_ogawa(&path)?);
    }
    let layers = layers.iter().map(|mapped| mapped.as_slice()).collect::<Vec<_>>();
    sample(&Archive::layered(archive.as_slice(), &layers)?)
}

fn geometry(
    archive: &Archive<'_>,
    object_path: &str,
    time: f64,
    read_flag: i64,
    velocity: Option<(&str, f32)>,
) -> anyhow::Result<ba_alembic::GeometrySample> {
    Ok(archive.geometry(
        archive.object(object_path)?,
        time,
        read_flag & 16 != 0,
        velocity,
    )?)
}
pub fn cached_geometry(
    file: &Blend<'_>,
    dir: &Path,
    modifier: Value<'_>,
    frame: f64,
) -> anyhow::Result<Option<ba_alembic::GeometrySample>> {
    use super::eval::cache_geometry::{
        c_string, resolve_cache_file_path, saved_fps, substitute_sequence_frame,
    };
    use anyhow::Context;
    let Some(cache) = modifier.follow("cache_file") else {
        return Ok(None);
    };
    let raw = c_string(cache, "filepath");
    if !Path::new(&raw)
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("abc"))
    {
        return Ok(None);
    }
    let fps = saved_fps(file);
    let time = time(cache, frame, fps);
    let sequence = cache.int("is_sequence") != 0;
    let path = if sequence {
        substitute_sequence_frame(&raw, time as i32)
    } else {
        raw
    };
    let path = resolve_cache_file_path(&path, dir)
        .with_context(|| format!("missing cache file '{path}'"))?;
    let name = c_string(cache, "velocity_name");
    let scale = modifier.float("velocity_scale")
        * if cache.int("velocity_unit") == 0 {
            fps as f32
        } else {
            1.
        };
    let velocity = (!name.is_empty() && scale != 0.).then_some((name.as_str(), scale));
    with_cache_archive(cache, dir, &path, |archive| geometry(
        archive,
        &c_string(modifier, "object_path"),
        time,
        modifier.int("read_flag"),
        velocity,
    )).map(Some)
}
pub fn radii(a: Option<&Attribute>, positions: usize, counts: &[u32]) -> Vec<f32> {
    let Some(a) = a else {
        return Vec::new();
    };
    let Values::Floats(values) = &a.values else {
        return Vec::new();
    };
    if a.extent != 1 {
        return Vec::new();
    }
    if (a.scope == Scope::Constant || a.scope == Scope::Uniform && counts.is_empty())
        && values.len() == 1
    {
        vec![values[0] * 0.5; positions]
    } else if a.scope == Scope::Uniform && values.len() == counts.len() {
        counts
            .iter()
            .zip(values)
            .flat_map(|(&n, &v)| std::iter::repeat_n(v * 0.5, n as usize))
            .collect()
    } else if values.len() == positions {
        values.iter().map(|v| v * 0.5).collect()
    } else {
        Vec::new()
    }
}
pub(super) fn stage_geometry(
    cache: Value<'_>,
    directory: &Path,
    path: &Path,
    object_path: &str,
    time: f64,
    opts: &ba_blend::mesh::cache::MeshSeqReadOptions<'_>,
    render: bool,
) -> anyhow::Result<(Mesh, Vec<GenericAttribute>, Vec<String>)> {
    use anyhow::Context;
    // Blender reads no velocity without a name or with a zero scale.
    let velocity = (opts.read_velocity && !opts.velocity_name.is_empty() && opts.velocity_factor != 0.)
        .then_some((opts.velocity_name, opts.velocity_factor));
    let wants_layer = |name: &str| {
        (opts.read_uv || opts.read_color || opts.read_attributes)
            && opts.attribute_names.is_none_or(|names| names.contains(&name))
    };
    let sample = with_cache_archive(cache, directory, path, |archive| {
        Ok(archive.geometry_with_mesh_layers(
            archive.object(object_path)?, time, opts.interpolate, velocity, false, wants_layer,
        )?)
    })?;
    let mut mesh = match sample.geometry {
        Geometry::Mesh(mesh) => mesh,
        Geometry::Points(p) => {
            let radii = radii(p.widths.as_ref(), p.positions.len(), &[]);
            let mesh = ba_blend::strands::alembic::points(&p.positions, &radii)
                .context("cannot tessellate Alembic points within the render budget")?;
            return Ok((mesh, Vec::new(), sample.warnings));
        }
        Geometry::Curves(c) => {
            let mut radii = radii(c.widths.as_ref(), c.positions.len(), &c.counts);
            if radii.is_empty()
                && let Some(Attribute {
                    scope: Scope::Vertex | Scope::Varying,
                    values: Values::Floats(values),
                    extent: 1,
                    ..
                }) = &c.widths
            {
                radii.extend(values.iter().map(|r| 0.5 * r));
            }
            let mut warnings = sample.warnings;
            if c.basis[2] > 3 {
                warnings.push("unsupported Alembic curve basis; rendering control polygon".into());
            }
            let (mesh, knots_valid) = ba_blend::strands::alembic::archive_splines(
                &c.positions,
                &c.counts,
                &radii,
                &c.weights,
                &c.orders,
                &c.knots,
                c.basis,
                render,
            )
            .context("cannot tessellate Alembic curves within the render budget")?;
            if !knots_valid {
                warnings.push("Invalid Alembic custom knot layout retained in the archive; evaluating the implicit knots".into());
            }
            return Ok((mesh, Vec::new(), warnings));
        }
        Geometry::Camera(_) => anyhow::bail!("a camera is not a geometry cache"),
    };
    if !opts.read_uv {
        mesh.uv = None;
        mesh.attributes.retain(|a| a.extent != 2);
    }
    if !opts.read_color {
        mesh.attributes
            .retain(|a| !matches!(a.interpretation.as_str(), "rgb" | "rgba"));
    }
    if !opts.read_attributes {
        mesh.attributes.retain(|a| {
            matches!(a.interpretation.as_str(), "rgb" | "rgba")
                || a.extent == 2
                || a.name == "velocity"
        });
    }
    let (mesh, attrs, mut warnings) = mesh_from_sample(mesh);
    warnings.extend(sample.warnings);
    Ok((mesh, attrs, warnings))
}
