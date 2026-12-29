//! Scene-level PLY import; the geometry decoder is shared with Geometry Nodes.

use super::model::{Mesh, Model};
use ba_core::ply::PlyData;
pub(super) use ba_core::ply::{ColorMode, srgb_to_linear};

pub(super) fn color_mode(value: Option<&serde_json::Value>) -> Result<ColorMode, super::CommandError> {
    match value.and_then(serde_json::Value::as_str) {
        Some("NONE") => Ok(ColorMode::None),
        Some("SRGB") => Ok(ColorMode::Srgb),
        Some("LINEAR") => Ok(ColorMode::Linear),
        _ if value.is_none() => Ok(ColorMode::Srgb),
        _ => Err(super::invalid("invalid PLY vertex colors mode", "Use NONE, SRGB or LINEAR.")),
    }
}

pub(super) fn mesh_model(data: PlyData, name: &str) -> Result<Model, String> {
    let mut mesh = Mesh::named(name);
    mesh.positions = data.positions;
    mesh.corners = data.corners;
    mesh.face_offsets = data.face_offsets;
    mesh.edges = data.edges;
    mesh.edges.retain(|[a, b]| a != b);
    let faces = mesh.face_count() > 0;
    let mut attributes = Vec::new();
    let normals = if faces && !data.normals.is_empty() {
        if data.normals.iter().flatten().any(|value| !value.is_finite()) {
            return Err(format!("mesh '{}' has a non-finite normal", mesh.name));
        }
        Some(data.normals)
    } else {
        if !data.normals.is_empty() {
            attributes.push(("normal".to_owned(), 3, data.normals.into_flattened()));
        }
        None
    };
    if !data.uvs.is_empty() {
        mesh.uvs = mesh.corners.iter().map(|&v| data.uvs[v as usize]).collect();
    }
    attributes.extend(data.custom.into_iter().map(|(name, values)| (name, 1, values)));
    let colors = (!data.colors.is_empty()).then_some(data.colors);
    if let Some(colors) = &colors {
        let corners = mesh.corners.iter().map(|&v| colors[v as usize]).collect();
        mesh.colors.push(("Col".into(), corners));
    }
    let mut model = Model { meshes: vec![mesh], ..Default::default() };
    model.obj.point_colors.push(colors);
    model.obj.point_normals.push(normals);
    model.obj.attributes.push(attributes);
    model.sanitize()?;
    Ok(model)
}

#[cfg(test)]
pub(super) fn read(bytes: &[u8], name: &str, mode: ColorMode) -> Result<Model, String> {
    mesh_model(ba_core::ply::read(bytes, mode)?, name)
}

#[cfg(test)]
pub(super) fn write(model: &Model, ascii: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    super::mesh_export::model_ply(model, ascii, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}
