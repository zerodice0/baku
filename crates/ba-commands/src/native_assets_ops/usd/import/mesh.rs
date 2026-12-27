//! `USDMeshReader`: topology, normals, creases, primvars and material subsets
//! as the columns of a Blender mesh.
use super::material::{self, MaterialRef};
use super::skel::{self, Skinning};
use super::values::{self, Column};
use super::{Reading, SubdivisionModifier};
use ba_core::dom::MeshAttributeDomain as Domain;
use openusd::{
    sdf,
    usd::{Attribute, Prim},
    vt::Value,
};
use std::{borrow::Cow, collections::HashMap};

/// Custom normals per corner, or per vertex.
pub(super) struct Normals {
    pub values: Vec<[f32; 3]>,
    pub from_vertices: bool,
}

#[derive(Default)]
pub(super) struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub face_offsets: Vec<i32>,
    pub corner_verts: Vec<i32>,
    pub sharp_faces: bool,
    pub normals: Option<Normals>,
    pub crease_verts: Option<Vec<f32>>,
    pub crease_edges: Option<Vec<([i32; 2], f32)>>,
    pub attributes: Vec<(String, Domain, Column)>,
    pub uv_active: Option<String>,
    pub color_active: Option<String>,
    pub material_indices: Vec<i32>,
    pub slots: Vec<MaterialRef>,
    pub skinning: Skinning,
    pub subdivision: Option<SubdivisionModifier>,
}

impl Mesh {
    pub(super) fn face_count(&self) -> usize {
        self.face_offsets.len().saturating_sub(1)
    }

    fn put(&mut self, name: String, domain: Domain, column: Column) {
        match self.attributes.iter_mut().find(|a| a.0 == name) {
            Some(slot) => *slot = (name, domain, column),
            None => self.attributes.push((name, domain, column)),
        }
    }
}

/// Faces as `read_faces` leaves them, without those Blender's validation drops.
fn faces(mesh: &mut Mesh, counts: &[i32], indices: &[i32], left_handed: bool) -> bool {
    let verts = mesh.positions.len();
    mesh.face_offsets = Vec::with_capacity(counts.len() + 1);
    mesh.face_offsets.push(0);
    mesh.corner_verts = Vec::with_capacity(indices.len());
    let mut start = 0_usize;
    let mut clean = true;
    let mut seen = HashMap::new();
    for (face, &count) in counts.iter().enumerate() {
        let size = match usize::try_from(count) {
            Ok(n) if n >= 3 && n <= indices.len() - start => n,
            _ => {
                clean = false;
                continue;
            }
        };
        let span = &indices[start..start + size];
        start += size;
        let first = mesh.corner_verts.len();
        let mut valid = true;
        for i in 0..size {
            let v = span[if left_handed { size - 1 - i } else { i }];
            if !usize::try_from(v).is_ok_and(|v| v < verts) {
                valid = false;
                break;
            }
            // A repeated vertex makes the face invalid.
            if size <= 8 {
                valid &= !mesh.corner_verts[first..].contains(&v);
            } else {
                valid &= seen.insert(v, face) != Some(face);
            }
            mesh.corner_verts.push(v);
        }
        if valid {
            mesh.face_offsets.push(mesh.corner_verts.len() as i32);
        } else {
            clean = false;
            mesh.corner_verts.truncate(first);
        }
    }
    clean
}

/// Per corner, the index of the source value a left handed face reverses.
fn reversed<'a>(offsets: &'a [i32]) -> impl Iterator<Item = usize> + 'a {
    offsets
        .windows(2)
        .flat_map(|f| (f[0] as usize..f[1] as usize).rev())
}

/// Blender's `sharpness_to_crease`.
fn crease(sharpness: f32, raw: bool) -> f32 {
    if raw { sharpness } else { (sharpness * 0.1).sqrt() }.clamp(0.0, 1.0)
}

fn array(prim: &Prim, name: &str) -> Result<Option<Value>, String> {
    values::get(prim, name)
}

fn int_array(prim: &Prim, name: &str) -> Result<Vec<i32>, String> {
    Ok(array(prim, name)?.and_then(values::ints).unwrap_or_default())
}

fn float_array(prim: &Prim, name: &str) -> Result<Vec<f32>, String> {
    Ok(array(prim, name)?.and_then(values::floats).unwrap_or_default())
}

const CONTROL: [&str; 8] = [
    "points",
    "normals",
    "velocities",
    "creaseSharpnesses",
    "creaseLengths",
    "creaseIndices",
    "cornerSharpnesses",
    "cornerIndices",
];

pub(super) fn time_varying(prim: &Prim) -> Result<bool, String> {
    if CONTROL.iter().any(|name| values::varies(&prim.attribute(*name))) {
        return Ok(true);
    }
    Ok(values::primvar_attributes(prim)?.iter().any(|attr| {
        let name = values::stripped(attr);
        name != "velocity" && values::varies(attr)
    }))
}

/// `add_value`: how a USD interpolation maps to a mesh domain.
fn domain(interpolation: &str) -> Option<Domain> {
    Some(match interpolation {
        "faceVarying" => Domain::Corner,
        "vertex" | "varying" | "constant" => Domain::Point,
        "face" | "uniform" => Domain::Face,
        _ => return None,
    })
}

struct Sizes {
    points: usize,
    corners: usize,
    faces: usize,
}

impl Sizes {
    fn of(&self, domain: Domain) -> usize {
        match domain {
            Domain::Point => self.points,
            Domain::Corner => self.corners,
            Domain::Face => self.faces,
            Domain::Edge => 0,
        }
    }
}

fn to_linear(column: &mut Column, attr: &Attribute) {
    if let Column::Color(colors) = column
        && values::srgb_encoded(attr)
    {
        for c in colors {
            for v in &mut c[..3] {
                *v = values::linear(*v);
            }
        }
    }
}

/// `read_generic_mesh_primvar`.
pub(super) fn generic_primvar(
    mesh: &mut Mesh,
    primvar: values::Primvar,
    left_handed: bool,
    warnings: &mut Vec<String>,
) {
    let values::Primvar { name, attr, type_name, interpolation, column } = primvar;
    let (Some(domain), true) = (domain(&interpolation), values::is_convertible(&type_name)) else {
        warnings.push(format!(
            "Primvar '{name}' (interpolation {interpolation}, type {type_name}) cannot be converted to Blender"
        ));
        return;
    };
    if column.len() == 0 {
        return;
    }
    let sizes = Sizes {
        points: mesh.positions.len(),
        corners: mesh.corner_verts.len(),
        faces: mesh.face_count(),
    };
    // Face colors go to corners, which the viewport can show.
    if name == "displayColor" && matches!(interpolation.as_str(), "uniform" | "constant") && values::is_color(&type_name) {
        let mut column = if interpolation == "constant" {
            column.gather((0..sizes.corners).map(|_| 0))
        } else {
            column.gather(
                mesh.face_offsets
                    .windows(2)
                    .enumerate()
                    .flat_map(|(face, f)| (f[0]..f[1]).map(move |_| face)),
            )
        };
        to_linear(&mut column, &attr);
        mesh.put(name, Domain::Corner, column);
        return;
    }
    let size = sizes.of(domain);
    let mut column = if interpolation == "constant" {
        column.gather((0..size).map(|_| 0))
    } else if interpolation == "faceVarying" && left_handed {
        column.gather(reversed(&mesh.face_offsets))
    } else if interpolation == "faceVarying" {
        column.gather(0..size)
    } else {
        column.fit(size)
    };
    to_linear(&mut column, &attr);
    mesh.put(name, domain, column);
}

/// `read_uv_data_primvar`.
fn uv_primvar(mesh: &mut Mesh, primvar: values::Primvar, left_handed: bool, warnings: &mut Vec<String>) {
    let values::Primvar { name, attr, interpolation, column, .. } = primvar;
    if column.len() == 0 {
        return;
    }
    let expected = if interpolation == "faceVarying" { mesh.corner_verts.len() } else { mesh.positions.len() };
    if column.len() != expected {
        warnings.push(format!(
            "USD Import: UV attribute value '{}' count inconsistent with interpolation type",
            attr.name()
        ));
        return;
    }
    let column = if interpolation != "faceVarying" {
        column.gather(mesh.corner_verts.iter().map(|&v| v as usize))
    } else if left_handed {
        column.gather(reversed(&mesh.face_offsets))
    } else {
        column
    };
    mesh.put(name, Domain::Corner, column);
}

fn read_normals(prim: &Prim, mesh: &mut Mesh, left_handed: bool, warnings: &mut Vec<String>) -> Result<(), String> {
    // `primvars:normals` takes precedence over `normals`.
    let primvar = prim.attribute("primvars:normals");
    let (values, interpolation) = match values::value(&primvar)? {
        Some(value) => {
            let column = values::flattened(&primvar, value)?;
            let Some(Column::Float3(v)) = column else { return Ok(()) };
            (v, values::interpolation(&primvar, "constant"))
        }
        None => {
            let attr = prim.attribute("normals");
            let v = values::value(&attr)?.and_then(values::float3s).unwrap_or_default();
            (v, values::interpolation(&attr, "vertex"))
        }
    };
    if values.is_empty() {
        return Ok(());
    }
    let mismatch = |what: &str, warnings: &mut Vec<String>| {
        warnings.push(format!("{what} normal count mismatch for mesh '{}'", prim.path()));
    };
    match interpolation.as_str() {
        "faceVarying" => {
            if values.len() != mesh.corner_verts.len() {
                mismatch("Loop", warnings);
                return Ok(());
            }
            let values = if left_handed {
                reversed(&mesh.face_offsets).map(|i| values[i]).collect()
            } else {
                values
            };
            mesh.normals = Some(Normals { values, from_vertices: false });
        }
        "uniform" => {
            if values.len() != mesh.face_count() {
                mismatch("Uniform", warnings);
                return Ok(());
            }
            let values = mesh
                .face_offsets
                .windows(2)
                .zip(&values)
                .flat_map(|(f, &n)| (f[0]..f[1]).map(move |_| n))
                .collect();
            mesh.normals = Some(Normals { values, from_vertices: false });
        }
        "vertex" | "varying" => {
            if values.len() != mesh.positions.len() {
                mismatch("Vertex varying", warnings);
                return Ok(());
            }
            mesh.normals = Some(Normals { values, from_vertices: true });
        }
        _ => {}
    }
    Ok(())
}

fn read_creases(prim: &Prim, mesh: &mut Mesh, raw: bool, warnings: &mut Vec<String>) -> Result<(), String> {
    let corners = int_array(prim, "cornerIndices")?;
    let sharpness = float_array(prim, "cornerSharpnesses")?;
    let verts = mesh.positions.len();
    if !corners.is_empty() && !sharpness.is_empty() {
        if corners.len() > verts {
            warnings.push(format!("Too many vertex creases for mesh {}", prim.path()));
        } else if corners.len() != sharpness.len() {
            warnings.push(format!("Vertex crease and sharpness count mismatch for mesh {}", prim.path()));
        } else {
            let mut values = vec![0.0; verts];
            for (&i, &s) in corners.iter().zip(&sharpness) {
                if let Some(slot) = usize::try_from(i).ok().and_then(|i| values.get_mut(i)) {
                    *slot = crease(s, raw);
                }
            }
            mesh.crease_verts = Some(values);
        }
    }
    let lengths = int_array(prim, "creaseLengths")?;
    let indices = int_array(prim, "creaseIndices")?;
    let sharpness = float_array(prim, "creaseSharpnesses")?;
    if lengths.is_empty() || indices.is_empty() || sharpness.is_empty() {
        return Ok(());
    }
    if lengths.len() != sharpness.len() {
        warnings.push(format!("Edge crease and sharpness count mismatch for mesh {}", prim.path()));
        return Ok(());
    }
    let mut edges = Vec::new();
    let mut start = 0_usize;
    for (&length, &s) in lengths.iter().zip(&sharpness) {
        let Some(length) = usize::try_from(length).ok().filter(|&n| n >= 2) else {
            warnings.push(format!("Edge crease length {length} is invalid for mesh {}", prim.path()));
            break;
        };
        let Some(chain) = indices.get(start..start + length) else {
            warnings.push(format!("Edge crease lengths are out of bounds for mesh {}", prim.path()));
            break;
        };
        let value = crease(s, raw);
        edges.extend(chain.windows(2).map(|pair| ([pair[0], pair[1]], value)));
        start += length;
    }
    mesh.crease_edges = Some(edges);
    Ok(())
}

pub(super) struct Primvars {
    pub uv: bool,
    pub color: bool,
    pub attributes: bool,
}

/// `read_custom_data`.
fn read_primvars(
    prim: &Prim,
    mesh: &mut Mesh,
    left_handed: bool,
    read: &Primvars,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    if mesh.corner_verts.is_empty() {
        return Ok(());
    }
    let mut color_name: Option<String> = None;
    let mut uv_name: Option<String> = None;
    for primvar in values::primvars(prim, warnings)? {
        if matches!(primvar.name.as_str(), "velocity" | "normals")
            || matches!(primvar.type_name.as_str(), "quatd[]" | "quath[]")
        {
            continue;
        }
        if values::is_color(&primvar.type_name) {
            if read.color {
                if color_name.is_none() || primvar.name == "displayColor" {
                    color_name = Some(primvar.name.clone());
                }
                generic_primvar(mesh, primvar, left_handed, warnings);
            }
        } else if values::is_float2(&primvar.type_name)
            && matches!(primvar.interpolation.as_str(), "vertex" | "faceVarying" | "varying")
        {
            if read.uv {
                if uv_name.is_none() || primvar.name == "st" {
                    uv_name = Some(primvar.name.clone());
                }
                uv_primvar(mesh, primvar, left_handed, warnings);
            }
        } else if read.attributes {
            generic_primvar(mesh, primvar, left_handed, warnings);
        }
    }
    mesh.color_active = color_name;
    mesh.uv_active = uv_name;
    Ok(())
}

/// `assign_facesets_to_material_indices`, then `assign_materials`.
fn read_materials(prim: &Prim, mesh: &mut Mesh, reading: &mut Reading<'_>) -> Result<(), String> {
    let faces = mesh.face_count();
    mesh.material_indices = vec![0; faces];
    let purpose = reading.options.mtl_purpose;
    let mut slots: Vec<sdf::Path> = Vec::new();
    let subsets = prim.children().map_err(|e| e.to_string())?;
    for subset in subsets {
        if !material::is_type(&subset, "GeomSubset")? {
            continue;
        }
        let Some(path) = material::bound_material(reading.source.stage, &subset, purpose)? else {
            continue;
        };
        let element = values::token(&subset, "elementType")?.unwrap_or_else(|| "face".into());
        if element != "face" {
            reading.warnings.push(format!(
                "UsdGeomSubset '{}' uses unsupported elementType: {element}",
                subset.path()
            ));
            continue;
        }
        let slot = slots.iter().position(|p| *p == path).unwrap_or_else(|| {
            slots.push(path);
            slots.len() - 1
        });
        let mut bad = 0;
        if faces > 0 {
            for i in int_array(&subset, "indices")? {
                let clamped = usize::try_from(i).unwrap_or(0).min(faces - 1);
                bad += usize::from(clamped as i64 != i64::from(i));
                mesh.material_indices[clamped] = slot as i32;
            }
        }
        if bad > 0 {
            reading.warnings.push(format!(
                "UsdGeomSubset '{}' contains invalid indices; material assignment may be incorrect ({bad} were out of range)",
                subset.path()
            ));
        }
    }
    if slots.is_empty()
        && let Some(path) = material::bound_material(reading.source.stage, prim, purpose)?
    {
        slots.push(path);
    }
    for path in slots {
        if let Some(found) = reading.materials.material(&reading.source, &path, &mut reading.warnings)? {
            mesh.slots.push(found);
        }
    }
    let last = mesh.slots.len().saturating_sub(1) as i32;
    for index in &mut mesh.material_indices {
        *index = (*index).min(last);
    }
    Ok(())
}

pub(super) fn read(prim: &Prim, reading: &mut Reading<'_>) -> Result<Mesh, String> {
    let options = reading.options;
    let (points, counts, indices) = if let Some(columns) = &reading.columns {
        let points = columns.field(&prim.attribute("points"));
        let counts = columns.field(&prim.attribute("faceVertexCounts"));
        let indices = columns.field(&prim.attribute("faceVertexIndices"));
        let (points, (counts, indices)) = rayon::join(
            || points.and_then(|i| columns.vectors(i)),
            || rayon::join(
                || counts.and_then(|i| columns.ints(i)),
                || indices.and_then(|i| columns.ints(i)),
            ),
        );
        (points, counts, indices)
    } else {
        (None, None, None)
    };
    let positions = match points {
        Some(points) => points,
        None => array(prim, "points")?.and_then(values::float3s).unwrap_or_default(),
    };
    let mut mesh = Mesh { positions, ..Mesh::default() };
    let counts = match counts {
        Some(counts) => counts,
        None => Cow::Owned(int_array(prim, "faceVertexCounts")?),
    };
    let indices = match indices {
        _ if counts.is_empty() => Cow::Borrowed(&[][..]),
        Some(indices) => indices,
        None => Cow::Owned(int_array(prim, "faceVertexIndices")?),
    };
    let left_handed = values::token(prim, "orientation")?.as_deref() == Some("leftHanded");
    let clean = faces(&mut mesh, &counts, &indices, left_handed);
    if !clean {
        reading.warnings.push(format!(
            "Invalid face data detected for mesh '{}'. Automatic correction will be used, but some data will most likely be lost",
            prim.path()
        ));
    }
    read_creases(prim, &mut mesh, reading.blender_before_44, &mut reading.warnings)?;
    read_normals(prim, &mut mesh, left_handed, &mut reading.warnings)?;
    let read = Primvars {
        uv: options.read_mesh_uvs,
        color: options.read_mesh_colors,
        attributes: options.read_mesh_attributes,
    };
    if let Some(velocities) = array(prim, "velocities")?.and_then(values::float3s)
        && !velocities.is_empty()
    {
        let column = Column::Float3(velocities).fit(mesh.positions.len());
        mesh.put("velocity".into(), Domain::Point, column);
    }
    read_primvars(prim, &mut mesh, left_handed, &read, &mut reading.warnings)?;
    if options.import_materials {
        read_materials(prim, &mut mesh, reading)?;
    }
    if options.import_subdivision {
        let scheme = values::token(prim, "subdivisionScheme")?.unwrap_or_else(|| "catmullClark".into());
        if scheme == "catmullClark" {
            mesh.subdivision = Some(subdivision(prim)?);
        }
    }
    skel::bind_mesh(prim, &mut mesh, reading)?;
    Ok(mesh)
}

fn subdivision(prim: &Prim) -> Result<SubdivisionModifier, String> {
    let uv = values::token(prim, "faceVaryingLinearInterpolation")?.unwrap_or_else(|| "cornersPlus1".into());
    let boundary = values::token(prim, "interpolateBoundary")?.unwrap_or_else(|| "edgeAndCorner".into());
    Ok(SubdivisionModifier {
        uv_smooth: match uv.as_str() {
            "all" => "NONE",
            "cornersOnly" => "PRESERVE_CORNERS",
            "cornersPlus2" => "PRESERVE_CORNERS_JUNCTIONS_AND_CONCAVE",
            "boundaries" => "PRESERVE_BOUNDARIES",
            "none" => "SMOOTH_ALL",
            _ => "PRESERVE_CORNERS_AND_JUNCTIONS",
        },
        boundary_smooth: if boundary == "edgeOnly" { "ALL" } else { "PRESERVE_CORNERS" },
    })
}
