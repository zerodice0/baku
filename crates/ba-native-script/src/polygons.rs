//! Keep author polygons for bpy and Blender; BSG1 continues to consume
//! triangles. A bevel sees the cube's twelve edges, never its face diagonals.
use crate::{Document, Geometry, fallback, modifiers, studio::named};
use anyhow::{Context, Result, ensure};
use ba_geonodes_gpu::{Engine, Mesh, Topology, Vec3, evaluate_stack};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(crate) fn faces(doc: &Document, name: &str) -> Result<Option<Vec<Vec<u32>>>> {
    let Some(s) = named(&doc.studio["objects"], name) else {
        return Ok(None);
    };
    if s["faces"].is_null() {
        return Ok(None);
    }
    let mesh = &doc
        .meshes
        .iter()
        .find(|m| m.name == name)
        .context("missing polygon mesh")?
        .geometry;
    object_faces(mesh, Some(s))
}

pub(crate) fn object_faces(
    mesh: &Geometry,
    record: Option<&Value>,
) -> Result<Option<Vec<Vec<u32>>>> {
    let Some(value) = record.and_then(|r| r.get("faces")).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let faces: Vec<Vec<u32>> = serde_json::from_value(value.clone())?;
    ensure!(
        faces.iter().all(
            |face| face.len() >= 3 && face.iter().all(|&i| (i as usize) < mesh.positions.len())
        ),
        "invalid polygon index"
    );
    ensure!(
        faces.iter().map(|f| f.len() - 2).sum::<usize>() == mesh.indices.len(),
        "polygon and triangle counts diverged"
    );
    Ok(Some(faces))
}

pub(crate) fn edge_count(faces: &[Vec<u32>]) -> usize {
    let mut edges = HashSet::new();
    for f in faces {
        for (&a, &b) in f.iter().zip(f.iter().cycle().skip(1)) {
            edges.insert((a.min(b), a.max(b)));
        }
    }
    edges.len()
}

pub(crate) fn apply(doc: &mut Document, name: &str, m: &Value) -> Result<Option<Value>> {
    let polygon_faces = faces(doc, name)?;
    let studio = named(&doc.studio["objects"], name);
    let uv = studio.and_then(|record| record["uv"].as_array());
    if m["type"] == "BOOLEAN" {
        if m["_apply_to_original"] == true && uv.is_some_and(|uv| !uv.is_empty()) {
            return Err(fallback("BOOLEAN: direct apply does not preserve authored UVs; use the daemon"));
        }
        return Ok(None);
    }
    if polygon_faces.is_none() && uv.is_none() {
        return Ok(None);
    }
    let object_index = doc.meshes.iter().position(|o| o.name == name).context("missing mesh")?;
    let base = &doc.meshes[object_index].geometry;
    let faces = polygon_faces.unwrap_or_else(|| base.indices.iter().map(|triangle| triangle.to_vec()).collect());
    let source_uv: Vec<[f32; 2]> = uv.map_or_else(|| Ok(Vec::new()), |values| {
        values.iter().map(|row| {
            let u = row.get(0).and_then(Value::as_f64).context("invalid loop UV")?;
            let v = row.get(1).and_then(Value::as_f64).context("invalid loop UV")?;
            Ok::<_, anyhow::Error>([u as f32,v as f32])
        }).collect()
    })?;
    ensure!(source_uv.is_empty() || source_uv.len() == faces.iter().map(Vec::len).sum::<usize>(), "invalid authored loop UVs");
    let (positions, polygons, mut uv) = if m["type"] == "TRIANGULATE" {
        let output = modifiers::triangulate_polygons(doc, name, m, &faces, &source_uv)?;
        let uv = if source_uv.is_empty() { Vec::new() } else {
            output.faces.iter().flat_map(|f| f.corners.iter().map(|c| c.uv.to_array())).collect()
        };
        let polygons = output.faces.iter().map(|f| f.corners.iter().map(|c| c.vertex as u32).collect()).collect();
        let positions = output.positions.into_iter().map(|p| p.to_array()).collect();
        (positions, polygons, uv)
    } else {
        let modifier = modifiers::polygon_modifier(doc, name, m)?;
        let mut topology = Topology::default();
        for f in &faces { topology.push(f); }
        let vertices = base.positions.iter().copied().map(Vec3::from_array).collect::<Vec<_>>();
        let engine = Engine::auto();
        let mesh = Mesh::new(&Engine::cpu(), &vertices, topology, &[])?;
        let output = evaluate_stack(&engine, &mesh, std::slice::from_ref(&modifier))?;
        let uv = if source_uv.is_empty() { Vec::new() } else {
            if m["use_mirror_u"] == true || m["use_mirror_v"] == true {
                return Err(fallback("MIRROR: direct apply does not support UV mirroring"));
            }
            let fvar = if m["type"] == "SUBSURF" {
                let smooth = match m["uv_smooth"].as_str() {
                    Some("NONE") => 0,
                    Some("PRESERVE_CORNERS") => 1,
                    Some("PRESERVE_CORNERS_AND_JUNCTIONS") => 2,
                    Some("PRESERVE_CORNERS_JUNCTIONS_AND_CONCAVE") => 3,
                    Some("ALL") => 5,
                    _ => 4,
                };
                Some((smooth, m["quality"].as_f64().unwrap_or(3.) as u32))
            } else { None };
            ba_core::blend_bridge::remap_corners_uv(&modifier, &mesh, &output, &source_uv, fvar)
                .map_err(|error| fallback(format!("{}: {error:#}", m["type"])))?
        };
        let positions = engine.download(&output.positions)?.iter().map(|v| v.truncate().to_array()).collect();
        let polygons = output.topology.faces().map(<[u32]>::to_vec).collect();
        (positions, polygons, uv)
    };
    let polygons: Vec<Vec<u32>> = polygons;
    let mut indices = Vec::new();
    for f in &polygons {
        for pair in f[1..].windows(2) { indices.push([f[0],pair[0],pair[1]]); }
    }
    ensure!(indices.len() <= 2_000_000, "evaluated modifier too large");
    if !uv.is_empty() && m["_merge_customdata"] == true && !matches!(m["type"].as_str(), Some("DISPLACE")) {
        let mut by_vertex: HashMap<u32,Vec<[f32; 2]>> = HashMap::new();
        for (&v, value) in polygons.iter().flatten().zip(&mut uv) {
            let seen = by_vertex.entry(v).or_default();
            if let Some(same) = seen.iter().find(|other| {
                (other[0]-value[0]).powi(2)+(other[1]-value[1]).powi(2)<1.0e-10
            }) { *value = *same; } else { seen.push(*value); }
        }
    }
    let uv = if uv.is_empty() { Value::Null } else { json!(uv) };
    doc.meshes[object_index].geometry = Geometry { positions, indices }.into();
    if let Some(record) = Arc::make_mut(&mut doc.studio)["objects"].as_array_mut()
        .and_then(|objects| objects.iter_mut().find(|record| record["name"] == name)) {
        record["uv"] = uv.clone();
    }
    modifiers::report_bake(doc, name, m);
    Ok(Some(json!({"faces":polygons,"uv":uv})))
}
pub(crate) const CUBE: [[u32; 4]; 6] = [
    [0, 3, 2, 1],
    [4, 5, 6, 7],
    [0, 1, 5, 4],
    [1, 2, 6, 5],
    [2, 3, 7, 6],
    [3, 0, 4, 7],
];
