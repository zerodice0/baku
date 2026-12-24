use super::{Node, SceneData};
use crate::native_assets_ops::{model::Mesh, scene::id_name};
use ba_core::dom::{Handle, Kind, NativeEngine, Result, ShimError};
use serde_json::json;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub(in super::super) struct Source {
    pub prim: String,
    pub metres: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(in super::super) struct Frame {
    pub positions: Vec<[f32; 3]>,
    pub corners: Vec<u32>,
    pub offsets: Vec<u32>,
}

pub(super) fn attach(
    engine: &mut NativeEngine,
    stage: &SceneData,
    index: usize,
    object: Handle,
    cache: &mut Option<Handle>,
) -> Result<()> {
    let Some(source) = stage.cache_sources.get(&index) else {
        return Ok(());
    };
    let path = stage
        .cache_path
        .as_ref()
        .ok_or_else(|| ShimError::invalid("USD cache has no source path"))?;
    let cache = match *cache {
        Some(cache) => cache,
        None => {
            let file = path.file_name().and_then(|s| s.to_str()).unwrap_or("USD");
            let h = engine.create(Kind::CacheFile, &id_name(engine, file, "USD"))?;
            engine.set_json(h, "filepath", json!(path))?;
            engine.set_json(h, "scale", json!(source.metres))?;
            *cache = Some(h);
            h
        }
    };
    let modifier =
        engine.create_modifier(object, "MESH_SEQUENCE_CACHE", "USD Mesh Sequence Cache")?;
    engine.set_ptr(modifier, "cache_file", Some(cache))?;
    engine.set_json(modifier, "object_path", json!(source.prim))?;
    engine.set_json(modifier, "use_vertex_interpolation", json!(true))?;
    Ok(())
}

pub(super) fn set_path(stage: &mut SceneData, origin: &Path) {
    if !stage.cache_sources.is_empty() {
        stage.cache_path =
            Some(std::fs::canonicalize(origin).unwrap_or_else(|_| origin.to_owned()));
    }
}

pub(super) fn sample(
    engine: &NativeEngine,
    node: &Node,
    object: Handle,
    warnings: &mut Vec<String>,
) -> Result<Frame> {
    let mesh = engine
        .evaluated_polygon_mesh(object, warnings)?
        .ok_or_else(|| {
            ShimError::invalid(format!(
                "'{}': could not sample USD polygon mesh",
                node.name
            ))
        })?;
    Ok(Frame {
        positions: mesh.positions,
        corners: mesh.corner_verts.into_iter().map(|v| v as u32).collect(),
        offsets: mesh.face_offsets.into_iter().map(|v| v as u32).collect(),
    })
}

pub(super) fn assign_base(mesh: &mut Mesh, sample: &Frame) {
    if mesh.corners != sample.corners || mesh.face_offsets != sample.offsets {
        mesh.normals.clear();
        mesh.uvs.clear();
        mesh.extra_uvs.clear();
        mesh.colors.clear();
        mesh.custom_attrs.clear();
        mesh.face_slots.clear();
    }
    mesh.positions.clone_from(&sample.positions);
    mesh.corners.clone_from(&sample.corners);
    mesh.face_offsets.clone_from(&sample.offsets);
}
